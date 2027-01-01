//! Reproducible Linux PTY input benchmark for Bruiser.
//!
//! Compares the active Bruiser input backend (Jab on Linux from 0.1.1 onwards,
//! or Crossterm 0.29 when built against Bruiser 0.1.0) on:
//!
//! - Single-key round-trip latency (200 warm-up + 1,000 measured keys)
//! - Paced plain-ASCII throughput (1,000-byte bursts)
//! - Paced CSI Up-Arrow throughput (900-byte bursts)
//! - Idle CPU usage over 1.0 s (`20 x 50 ms` `poll_event`)
//! - Process RSS and peak memory (`VmRSS` / `VmHWM`)
//! - Optional unpaced 20 KB ASCII burst (`--burst`)

use std::env;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, IntoRawFd};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use bruiser::{Event, KeyCode, KeyEvent, Terminal};
use rustix::fs::{Mode, OFlags, open};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, Winsize, tcgetattr, tcsetwinsize};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModeKind {
    Paced,
    Long,
    Burst,
}

impl ModeKind {
    fn from_args() -> (String, Self) {
        let mut label = String::from("bench");
        let mut mode = Self::Paced;
        for arg in env::args().skip(1) {
            match arg.as_str() {
                "--long" => mode = Self::Long,
                "--burst" => mode = Self::Burst,
                other => label = other.to_string(),
            }
        }
        (label, mode)
    }

    fn rounds(self) -> usize {
        match self {
            Self::Long => 1_000,
            Self::Paced | Self::Burst => 20,
        }
    }

    fn flag(self) -> &'static str {
        match self {
            Self::Paced => "",
            Self::Long => "--long",
            Self::Burst => "--burst",
        }
    }
}

fn read_rss_kib() -> (u64, u64) {
    let text = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mut rss = 0;
    let mut hwm = 0;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("VmHWM:") {
            hwm = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    (rss, hwm)
}

fn read_cpu_us() -> u64 {
    let stat = fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let after_comm = stat.rsplit_once(')').map(|(_, r)| r).unwrap_or("");
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // fields[11] = utime, fields[12] = stime in clock ticks (100 Hz on Linux)
    let utime: u64 = fields.get(11).and_then(|s| s.parse().ok()).unwrap_or(0);
    let stime: u64 = fields.get(12).and_then(|s| s.parse().ok()).unwrap_or(0);
    (utime + stime) * 10_000
}

fn child_main(label: &str, mode: ModeKind) {
    let _ = rustix::process::setsid();
    let slave_path = env::var("BENCH_SLAVE").unwrap();
    let _ctty = open(&slave_path, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty()).unwrap();
    let ack_path = env::var("BENCH_ACK").unwrap();
    let mut ack = File::options().write(true).open(&ack_path).unwrap();

    let mut terminal = Terminal::new().expect("Terminal::new");
    let (rss_init, _) = read_rss_kib();
    let rounds = mode.rounds();

    // 1. Latency: 200 warm-up + 1,000 measured single-key round trips
    for _ in 0..1200 {
        let ev = terminal.read_event().expect("read latency");
        assert_eq!(ev, Event::Key(KeyEvent::new(KeyCode::Char('a'))));
        ack.write_all(&[1]).unwrap();
    }

    // 2. Throughput: rounds x 1,000 ASCII keys
    let t_ascii = Instant::now();
    for _ in 0..rounds {
        for _ in 0..1_000 {
            let ev = terminal.read_event().expect("read ascii");
            assert_eq!(ev, Event::Key(KeyEvent::new(KeyCode::Char('x'))));
        }
        ack.write_all(&[2]).unwrap();
    }
    let ascii_elapsed = t_ascii.elapsed();

    // 3. Throughput: rounds x 300 CSI Up-Arrow sequences (900-byte bursts)
    let t_csi = Instant::now();
    for _ in 0..rounds {
        for _ in 0..300 {
            let ev = terminal.read_event().expect("read csi");
            assert_eq!(ev, Event::Key(KeyEvent::new(KeyCode::Up)));
        }
        ack.write_all(&[3]).unwrap();
    }
    let csi_elapsed = t_csi.elapsed();

    // 4. Idle CPU over 1.0 s (20 x 50 ms poll_event)
    let cpu_before = read_cpu_us();
    let t_idle = Instant::now();
    for _ in 0..20 {
        assert!(
            !terminal
                .poll_event(Duration::from_millis(50))
                .expect("idle poll")
        );
    }
    let idle_wall = t_idle.elapsed();
    let cpu_delta_us = read_cpu_us().saturating_sub(cpu_before);

    let (rss_after, hwm_after) = read_rss_kib();
    drop(terminal);

    let report_path = env::var("BENCH_REPORT").unwrap();
    let mut rep = File::create(&report_path).unwrap();
    writeln!(
        rep,
        "{label}: ascii_kps={:.0} csi_kps={:.0} idle_wall_ms={:.1} idle_cpu_ms={:.2} rss_init_kib={rss_init} rss_after_kib={rss_after} hwm_kib={hwm_after}",
        (rounds * 1_000) as f64 / ascii_elapsed.as_secs_f64(),
        (rounds * 300) as f64 / csi_elapsed.as_secs_f64(),
        idle_wall.as_secs_f64() * 1000.0,
        cpu_delta_us as f64 / 1000.0,
    )
    .unwrap();
}

fn main() {
    let (label, mode) = ModeKind::from_args();
    if env::var_os("BENCH_CHILD").is_some() {
        child_main(&label, mode);
        return;
    }

    let master_fd = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC).unwrap();
    grantpt(&master_fd).unwrap();
    unlockpt(&master_fd).unwrap();
    tcsetwinsize(
        &master_fd,
        Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
    .unwrap();
    let slave_path = ptsname(&master_fd, Vec::new())
        .unwrap()
        .into_string()
        .unwrap();
    let mut master = File::from(master_fd);

    let tmp = env::temp_dir();
    let pid = std::process::id();
    let ack_fifo = tmp.join(format!("bruiser_bench_ack_{label}_{pid}.fifo"));
    let report_path = tmp.join(format!("bruiser_bench_rep_{label}_{pid}.txt"));
    let _ = fs::remove_file(&ack_fifo);
    let _ = fs::remove_file(&report_path);
    let status = Command::new("mkfifo").arg(&ack_fifo).status().unwrap();
    assert!(status.success(), "mkfifo failed");

    let open_slave = || {
        let fd = open(
            &slave_path,
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap();
        unsafe { File::from_raw_fd(fd.into_raw_fd()) }
    };
    let probe = open(
        &slave_path,
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap();

    let exe = env::current_exe().unwrap();
    let mut cmd = Command::new(exe);
    cmd.arg(&label);
    if !mode.flag().is_empty() {
        cmd.arg(mode.flag());
    }
    let mut child = cmd
        .env("BENCH_CHILD", "1")
        .env("BENCH_SLAVE", &slave_path)
        .env("BENCH_ACK", &ack_fifo)
        .env("BENCH_REPORT", &report_path)
        .stdin(Stdio::from(open_slave()))
        .stdout(Stdio::from(open_slave()))
        .stderr(Stdio::from(open_slave()))
        .spawn()
        .unwrap();
    // Drop `cmd` immediately so the parent does not keep slave PTY descriptors open.
    drop(cmd);

    let mut ack_read = File::open(&ack_fifo).unwrap();
    let drain_master = master.try_clone().unwrap();
    let drain = thread::spawn(move || {
        let mut r = drain_master;
        let mut buf = [0u8; 4096];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
        }
    });

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if !tcgetattr(&probe)
            .unwrap()
            .local_modes
            .contains(LocalModes::ICANON)
        {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }

    // 1. Latency measurement
    let mut one = [0u8; 1];
    let mut latencies_us = Vec::with_capacity(1000);
    for i in 0..1200 {
        let t0 = Instant::now();
        master.write_all(b"a").unwrap();
        master.flush().unwrap();
        ack_read.read_exact(&mut one).unwrap();
        if i >= 200 {
            latencies_us.push(t0.elapsed().as_nanos() as f64 / 1000.0);
        }
    }
    latencies_us.sort_by(|a, b| a.total_cmp(b));
    let p50 = latencies_us[500];
    let p95 = latencies_us[950];
    let p99 = latencies_us[990];

    // 2. ASCII key throughput
    let rounds = mode.rounds();
    if mode == ModeKind::Burst {
        // Single unpaced 20 KB burst (exposes Crossterm 0.29's edge-triggered stall).
        let ascii_burst = vec![b'x'; 20_000];
        master.write_all(&ascii_burst).unwrap();
        master.flush().unwrap();
        for _ in 0..rounds {
            ack_read.read_exact(&mut one).unwrap();
        }
    } else {
        // Paced 1,000-byte bursts so Crossterm's 1024-byte edge-triggered mio read drains.
        let ascii_chunk = [b'x'; 1000];
        for _ in 0..rounds {
            master.write_all(&ascii_chunk).unwrap();
            master.flush().unwrap();
            ack_read.read_exact(&mut one).unwrap();
        }
    }

    // 3. CSI Up-Arrow throughput (900-byte paced bursts)
    let csi_chunk = b"\x1b[A".repeat(300);
    for _ in 0..rounds {
        master.write_all(&csi_chunk).unwrap();
        master.flush().unwrap();
        ack_read.read_exact(&mut one).unwrap();
    }

    let status = child.wait().unwrap();
    assert!(status.success(), "{label} failed: {status}");
    drop(probe);
    drop(master);
    let _ = drain.join();

    let rep = fs::read_to_string(&report_path).unwrap();
    println!(
        "{} latency_p50_us={p50:.1} latency_p95_us={p95:.1} latency_p99_us={p99:.1}",
        rep.trim()
    );
    let _ = fs::remove_file(&ack_fifo);
    let _ = fs::remove_file(&report_path);
}
