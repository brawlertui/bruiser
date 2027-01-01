//! Adversarial review tests for Jab Slice 1 (the pure parser).
//!
//! `jab` is private, so its source is included by path. All regression tests
//! for findings JAB-1 through JAB-10 are enabled and run with `cargo test`.
#![allow(dead_code)]

#[path = "../src/event.rs"]
mod event;
#[path = "../src/jab/parser.rs"]
mod parser;

mod adversarial {
    use std::time::{Duration, Instant};

    use crate::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
    use crate::parser::{
        DISCARD_STALL_TIMEOUT, ESC_TIMEOUT, InputError, MAX_EVENTS, MAX_SEQUENCE_BYTES, Parser,
    };

    /// Feed `(gap in ms before the bytes, bytes)`, expiring and draining as a
    /// prompt reader would, then wait long enough for everything to expire.
    fn timed(steps: &[(u64, &[u8])]) -> Vec<Event> {
        let mut parser = Parser::new();
        let mut now = Instant::now();
        let mut out = Vec::new();
        for (gap, bytes) in steps {
            now += Duration::from_millis(*gap);
            parser.flush_expired(now);
            let mut rest = *bytes;
            while !rest.is_empty() {
                let used = parser.feed(rest, now);
                rest = &rest[used..];
                out.extend(std::iter::from_fn(|| parser.pop()));
            }
        }
        parser.flush_expired(now + Duration::from_secs(60));
        out.extend(std::iter::from_fn(|| parser.pop()));
        out
    }

    fn all(bytes: &[u8]) -> Vec<Event> {
        timed(&[(0, bytes)])
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code))
    }

    fn ch(c: char) -> Event {
        key(KeyCode::Char(c))
    }

    fn alt(c: char) -> Event {
        Event::Key(KeyEvent {
            code: KeyCode::Char(c),
            modifiers: KeyModifiers {
                shift: c.is_uppercase(),
                ctrl: false,
                alt: true,
            },
        })
    }

    fn rng(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    // ---- Properties that hold today ------------------------------------

    /// Structured random streams give the same events however they are split.
    #[test]
    fn random_streams_do_not_depend_on_byte_boundaries() {
        let parts: &[&[u8]] = &[
            b"\x1b",
            b"[",
            b"]",
            b"O",
            b"P",
            b"M",
            b"<",
            b"0;1;1",
            b"m",
            b"~",
            b"200",
            b";",
            b":3",
            b"A",
            b"\x07",
            b"\\",
            b"\x18",
            b"\x9c",
            b"\xe2\x98\x83",
            b"\xf0\x9f",
            b"\xc3",
            b"\xff",
            b" ",
            b"(",
            b"q",
            b"\r",
            b"\x03",
            b"35;5;5M",
        ];
        let mut seed = 0xD1B5_4A32_D192_ED03;
        for _ in 0..20_000 {
            let mut stream = Vec::new();
            for _ in 0..rng(&mut seed) % 24 {
                stream.extend_from_slice(parts[rng(&mut seed) as usize % parts.len()]);
            }
            let whole = all(&stream);
            let mut steps: Vec<(u64, &[u8])> = Vec::new();
            let mut rest = &stream[..];
            while !rest.is_empty() {
                let cut = 1 + rng(&mut seed) as usize % rest.len().min(5);
                steps.push((0, &rest[..cut]));
                rest = &rest[cut..];
            }
            assert_eq!(timed(&steps), whole, "stream {stream:02x?}");
        }
    }

    /// One byte adds at most two events (`MaybeString` lookahead flushing
    /// `Alt+<introducer>` plus the next byte), and `feed` reserves two slots
    /// before stepping from `MaybeString`.
    #[test]
    fn one_byte_adds_at_most_two_events() {
        let mut seed = 0xA076_1D64_78BD_642F;
        let mut parser = Parser::new();
        let now = Instant::now();
        for _ in 0..1_000_000 {
            let dense = b"\x1b\x1b[]OPMX^_<0;1~\x18\x07\\ a\xe2\x98\x83\xc3";
            let r = rng(&mut seed);
            let byte = if r & 1 == 0 {
                (r >> 8) as u8
            } else {
                dense[(r >> 8) as usize % dense.len()]
            };
            let before = parser.queued_events();
            assert_eq!(parser.feed(&[byte], now), 1);
            assert!(parser.queued_events() <= before + 2);
            assert!(parser.pending_len() <= MAX_SEQUENCE_BYTES + 2);
            while parser.pop().is_some() {}
        }
    }

    #[test]
    fn every_unicode_scalar_round_trips_split_and_with_alt() {
        let mut parser = Parser::new();
        let now = Instant::now();
        for c in ('\u{80}'..=char::MAX)
            .step_by(7)
            .chain(['\u{80}', char::MAX])
        {
            let mut buf = [0; 4];
            for with_alt in [false, true] {
                if with_alt {
                    parser.feed(b"\x1b", now);
                }
                for byte in c.encode_utf8(&mut buf).bytes() {
                    assert!(!parser.has_events());
                    parser.feed(&[byte], now);
                }
                let Some(Event::Key(got)) = parser.pop() else {
                    panic!("{c:?} lost");
                };
                assert_eq!(got.code, KeyCode::Char(c));
                assert_eq!(got.modifiers.alt, with_alt);
            }
        }
    }

    #[test]
    fn a_broken_character_never_eats_the_next_one() {
        let bad: [&[u8]; 8] = [
            b"\xc3",
            b"\xe2\x98",
            b"\xf0\x9f\x90",
            b"\xc0",
            b"\xf5",
            b"\xed\xa0\x80",
            b"\x80",
            b"\xf4\x90\x80\x80",
        ];
        for bytes in bad {
            let mut stream = bytes.to_vec();
            stream.extend_from_slice("é\x1b[A".as_bytes());
            assert_eq!(all(&stream), [ch('é'), key(KeyCode::Up)], "{bytes:02x?}");
        }
    }

    #[test]
    fn escape_sequence_ends_an_unterminated_string() {
        assert_eq!(all(b"\x1b]0;title\x1b[Ak"), [key(KeyCode::Up), ch('k')]);
        // So do CAN and SUB. Time alone does not (JAB-4).
        assert_eq!(all(b"\x1b]0;title\x18k"), [ch('k')]);
        assert_eq!(all(b"\x1b]0;title\x1ak"), [ch('k')]);
        assert_eq!(timed(&[(0, b"\x1b]0;x"), (60_000, b"k")]), []);
    }

    #[test]
    fn expiry_waits_while_the_queue_is_full() {
        let now = Instant::now();
        let mut parser = Parser::new();
        parser.feed(&vec![b'a'; MAX_EVENTS - 1], now);
        // The first Esc fills the queue and the second stays pending.
        assert_eq!(parser.feed(b"\x1b\x1b", now), 2);
        parser.flush_expired(now + ESC_TIMEOUT);
        assert_eq!(parser.queued_events(), MAX_EVENTS);
        parser.pop();
        parser.flush_expired(now + ESC_TIMEOUT);
        let last = std::iter::from_fn(|| parser.pop()).last();
        assert_eq!(last, Some(key(KeyCode::Esc)));
    }

    // ---- Regression tests for JAB-1 through JAB-10 ---------------------

    #[test]
    fn alt_space_and_punctuation_work() {
        for byte in b' '..=b'/' {
            assert_eq!(
                all(&[0x1b, byte]),
                [alt(byte as char)],
                "{:?}",
                byte as char
            );
        }
    }

    #[test]
    fn alt_punctuation_does_not_eat_the_next_key() {
        assert_eq!(all(b"\x1b.k"), [alt('.'), ch('k')]);
    }

    #[test]
    fn alt_right_bracket_works() {
        assert_eq!(all(b"\x1b]"), [alt(']')]);
    }

    #[test]
    fn alt_string_introducers_do_not_eat_rapid_typing() {
        for c in ['X', '^', 'P', '_'] {
            let stream = format!("\x1b{c}hello\r");
            assert_eq!(all(stream.as_bytes()).first(), Some(&alt(c)), "{c}");
        }
    }

    #[test]
    fn repeated_alt_p_is_not_collapsed() {
        assert_eq!(all(b"\x1bP\x1bP\x1bP"), [alt('P'), alt('P'), alt('P')]);
    }

    #[test]
    fn a_stalled_string_does_not_leak() {
        let got = timed(&[(0, b"\x1b]52;c;cm0g"), (40, b"LXJm\r\x1b\\")]);
        assert_eq!(got, []);
    }

    #[test]
    fn a_stalled_csi_does_not_leak() {
        assert_eq!(timed(&[(0, b"\x1b[1;5"), (40, b"A")]).len(), 1);
        assert_eq!(timed(&[(0, b"\x1b[<0;10;"), (40, b"5M")]).len(), 1);
    }

    #[test]
    fn a_stalled_character_survives() {
        assert_eq!(timed(&[(0, b"\xe2\x98"), (40, b"\x83")]), [ch('☃')]);
    }

    #[test]
    fn bracketed_paste_is_not_typed() {
        assert_eq!(all(b"\x1b[200~q\r\x1b[Ax\x1b[201~k"), [ch('k')]);
    }

    #[test]
    fn a_single_held_button_can_be_released_without_guessing() {
        for stream in [&b"\x1b[M\"!!\x1b[M#!!"[..], b"\x1b[34;1;1M\x1b[35;1;1M"] {
            let kinds: Vec<_> = all(stream)
                .into_iter()
                .filter_map(|event| match event {
                    Event::Mouse(mouse) => Some(mouse.kind),
                    _ => None,
                })
                .collect();
            assert_eq!(
                kinds,
                [
                    MouseEventKind::Press(MouseButton::Right),
                    MouseEventKind::Release(MouseButton::Right)
                ]
            );
        }
    }

    /// JAB-6, as revised by JAB-4: an endless string is never read as typing.
    /// The stall is reported as soon as the input pauses.
    #[test]
    fn a_flowing_unterminated_string_is_reported_once_it_pauses() {
        let mut parser = Parser::new();
        let mut now = Instant::now();
        parser.feed(b"\x1b]0;", now);
        for _ in 0..3_000 {
            now += Duration::from_millis(20); // one minute
            parser.flush_expired(now);
            parser.feed(b"\x03", now);
        }
        assert!(!parser.has_events());
        assert_eq!(parser.take_error(), None);
        parser.flush_expired(now + DISCARD_STALL_TIMEOUT);
        assert_eq!(parser.take_error(), Some(InputError::UnterminatedSequence));
        assert!(!parser.has_events());
    }

    #[test]
    fn backpressure_cannot_split_a_sequence() {
        let now = Instant::now();
        let mut parser = Parser::new();
        let mut input = vec![b'a'; MAX_EVENTS - 1];
        input.extend_from_slice(b"\x1b\x1b[A");
        let used = parser.feed(&input, now);
        let mut out: Vec<_> = std::iter::from_fn(|| parser.pop()).collect();
        // The application took longer than ESC_TIMEOUT to come back.
        let later = now + ESC_TIMEOUT;
        parser.flush_expired(later);
        parser.feed(&input[used..], later);
        out.extend(std::iter::from_fn(|| parser.pop()));
        assert_eq!(out[MAX_EVENTS - 1..], [key(KeyCode::Esc), key(KeyCode::Up)]);
    }

    #[test]
    fn cursor_report_at_home_is_not_f3() {
        assert_eq!(all(b"\x1b[1;1R"), []);
    }

    #[test]
    fn lock_bits_do_not_lose_the_key() {
        assert_eq!(all(b"\x1b[1;129A"), [key(KeyCode::Up)]);
    }

    #[test]
    fn csi_u_keys_are_read() {
        assert_eq!(all(b"\x1b[27u"), [key(KeyCode::Esc)]);
    }

    #[test]
    fn ctrl_c_survives_a_partial_sequence() {
        let ctrl_c = Event::Key(KeyEvent {
            code: KeyCode::Char('c'),
            modifiers: KeyModifiers::ctrl(),
        });
        for start in [&b"\x1b["[..], b"\x1b[1;5", b"\x1bO"] {
            let mut stream = start.to_vec();
            stream.push(0x03);
            assert_eq!(all(&stream).last(), Some(&ctrl_c), "{start:02x?}");
        }
    }

    #[test]
    fn escape_inside_an_x10_report_starts_again() {
        assert_eq!(all(b"\x1b[M \x1b[A"), [key(KeyCode::Up)]);
    }

    // ---- JAB-4 follow-up: time never turns a payload into typing --------

    /// Payload that would do harm if it were typed: Ctrl+C, Enter, command
    /// keys and a multibyte character. (Strings cannot hold a raw `ESC`.)
    const HOSTILE: &[u8] = b"dq:wq\r\x03\x04\n\t y\xe2\x98\x83";

    /// Every recognised payload: start, terminator, and the error if it stalls.
    const PAYLOADS: &[(&[u8], &[u8], InputError)] = &[
        (b"\x1b[200~", b"\x1b[201~", InputError::UnterminatedPaste),
        (b"\x1b]52;c;", b"\x1b\\", InputError::UnterminatedSequence),
        (b"\x1b]52;c;", b"\x07", InputError::UnterminatedSequence),
        (b"\x1bP1+r", b"\x1b\\", InputError::UnterminatedSequence),
        (b"\x1b_Gi=1;", b"\x1b\\", InputError::UnterminatedSequence),
    ];

    #[test]
    fn a_long_continuous_payload_is_never_typed() {
        for (start, end, _) in PAYLOADS {
            let mut steps = vec![(0, *start)];
            steps.extend(std::iter::repeat_n((100, HOSTILE), 300)); // 30 seconds
            steps.extend([(100, *end), (0, &b"k"[..])]);
            assert_eq!(timed(&steps), [ch('k')], "{start:02x?}");
        }
    }

    #[test]
    fn a_pause_inside_a_payload_is_never_typed() {
        for (start, end, _) in PAYLOADS {
            for gap in [501, 2_001, 5_001, 3_600_000] {
                let steps = [
                    (0, *start),
                    (gap, HOSTILE),
                    (gap, HOSTILE),
                    (gap, *end),
                    (0, b"k"),
                ];
                assert_eq!(timed(&steps), [ch('k')], "{start:02x?} {gap} ms");
            }
        }
    }

    /// The pause can fall anywhere after the start, including inside the
    /// terminator.
    #[test]
    fn a_pause_at_any_byte_of_a_payload_is_never_typed() {
        for (start, end, _) in PAYLOADS {
            let rest = [HOSTILE, end, b"k"].concat();
            for cut in 0..rest.len() {
                let steps = [(0, *start), (0, &rest[..cut]), (10_000, &rest[cut..])];
                assert_eq!(timed(&steps), [ch('k')], "{start:02x?} cut at {cut}");
            }
        }
    }

    /// The application is busy between reads, so the clock jumps although the
    /// bytes were already waiting. Nothing expires: that needs `EAGAIN` first.
    #[test]
    fn an_application_delayed_during_a_payload_types_nothing() {
        for (start, end, _) in PAYLOADS {
            let mut parser = Parser::new();
            let mut now = Instant::now();
            for bytes in [*start, HOSTILE, HOSTILE, *end, b"k"] {
                assert_eq!(parser.feed(bytes, now), bytes.len());
                now += Duration::from_secs(30);
            }
            assert_eq!(parser.pop(), Some(ch('k')), "{start:02x?}");
            assert_eq!(parser.pop(), None);
            assert_eq!(parser.take_error(), None);
        }
    }

    #[test]
    fn a_stalled_payload_reports_one_error_and_stays_discarded() {
        for (start, end, error) in PAYLOADS {
            let mut parser = Parser::new();
            let mut now = Instant::now();
            parser.feed(start, now);
            // A second stall, after more bytes, is reported again.
            for _ in 0..2 {
                parser.feed(HOSTILE, now);
                let deadline = now + DISCARD_STALL_TIMEOUT;
                assert_eq!(parser.next_deadline(), Some(deadline));
                parser.flush_expired(deadline - Duration::from_millis(1));
                assert_eq!(parser.take_error(), None);
                parser.flush_expired(deadline);
                assert_eq!(parser.take_error(), Some(*error), "{start:02x?}");
                // Reported once, and no deadline is left for a reader to spin on.
                assert_eq!(parser.next_deadline(), None);
                now = deadline + Duration::from_secs(60);
                parser.flush_expired(now);
                assert_eq!(parser.take_error(), None);
            }
            assert!(!parser.has_events());
            // The real terminator still gives back normal typing.
            parser.feed(end, now);
            parser.feed(b"\x1b[A\x03", now);
            assert_eq!(parser.pop(), Some(key(KeyCode::Up)));
            assert_eq!(
                parser.pop(),
                Some(Event::Key(KeyEvent {
                    code: KeyCode::Char('c'),
                    modifiers: KeyModifiers::ctrl(),
                }))
            );
            assert_eq!(parser.next_deadline(), None);
        }
    }

    #[test]
    fn a_paste_ends_only_at_its_own_marker() {
        // Near misses, other sequences and string terminators are all payload.
        let payload = b"\x1b[201\x1b[20~\x1b[200~\x1b[A\x1b\\\x07\x18\x1a\x1bq\x1b\x1b";
        let stream = [b"\x1b[200~", &payload[..], b"\x1b[201~k"].concat();
        assert_eq!(all(&stream), [ch('k')]);
        for cut in 6..stream.len() {
            let steps = [(0, &stream[..cut]), (10_000, &stream[cut..])];
            assert_eq!(timed(&steps), [ch('k')], "cut at {cut}");
        }
    }

    #[test]
    fn an_oversized_sequence_does_not_leak_over_time() {
        let long = [b'1'; MAX_SEQUENCE_BYTES + 1];
        let steps = [
            (0, &b"\x1b["[..]),
            (0, &long),
            (3_000, b"1;1"),
            (10_000, b"2A"),
            (0, b"k"),
        ];
        assert_eq!(timed(&steps), [ch('k')]);
    }

    #[test]
    fn reset_clears_a_discarded_payload_and_its_error() {
        let mut parser = Parser::new();
        let now = Instant::now();
        parser.feed(b"\x1b[200~x", now);
        parser.flush_expired(now + DISCARD_STALL_TIMEOUT);
        parser.reset();
        assert_eq!(parser.take_error(), None);
        parser.feed(b"k", now);
        assert_eq!(parser.pop(), Some(ch('k')));
    }

    /// Memory and work do not grow with the payload: nothing is stored or
    /// queued, and every read is consumed by one `feed` call. The time limit is
    /// generous, to catch a slowdown that grows with size and not a busy machine.
    #[test]
    fn a_huge_payload_uses_bounded_memory_and_time() {
        let chunk = HOSTILE.repeat(4096 / HOSTILE.len());
        for (start, end, _) in PAYLOADS {
            let mut parser = Parser::new();
            let now = Instant::now();
            parser.feed(start, now);
            let mut fed = 0;
            while fed < 4 * 1024 * 1024 {
                assert_eq!(parser.feed(&chunk, now), chunk.len());
                assert_eq!((parser.pending_len(), parser.queued_events()), (0, 0));
                fed += chunk.len();
            }
            parser.feed(end, now);
            parser.feed(b"k", now);
            assert_eq!(parser.pop(), Some(ch('k')));
            assert!(now.elapsed() < Duration::from_secs(20));
        }
    }

    // ---- Independent JAB-4 verification (TARS) -------------------------

    #[test]
    fn oversized_csi_stall_reports_error_and_keeps_discarding() {
        let mut parser = Parser::new();
        let mut now = Instant::now();
        parser.feed(b"\x1b[", now);
        assert!(!parser.is_discarding());
        let long = [b'1'; MAX_SEQUENCE_BYTES + 1];
        parser.feed(&long, now);
        assert!(parser.is_discarding());

        for _ in 0..2 {
            let deadline = now + DISCARD_STALL_TIMEOUT;
            assert_eq!(parser.next_deadline(), Some(deadline));
            parser.flush_expired(deadline);
            assert_eq!(parser.take_error(), Some(InputError::UnterminatedSequence));
            assert_eq!(parser.next_deadline(), None);
            assert!(parser.is_discarding());
            now = deadline + Duration::from_secs(10);
            parser.feed(b"2;3", now);
            assert!(!parser.has_events());
        }

        // Final byte ends DiscardCsi cleanly; subsequent key arrives normally.
        parser.feed(b"Ak", now);
        assert!(!parser.is_discarding());
        assert_eq!(parser.pop(), Some(ch('k')));
        assert_eq!(parser.pop(), None);
    }

    #[test]
    fn discard_string_stall_mid_st_preserves_esc_seen() {
        let mut parser = Parser::new();
        let now = Instant::now();
        parser.feed(b"\x1b]0;payload\x1b", now);
        assert!(parser.is_discarding());

        let later = now + DISCARD_STALL_TIMEOUT;
        parser.flush_expired(later);
        assert_eq!(parser.take_error(), Some(InputError::UnterminatedSequence));
        assert!(parser.is_discarding());

        // `\` must still complete ST rather than leaking as typing.
        parser.feed(b"\\k", later);
        assert!(!parser.is_discarding());
        assert_eq!(parser.pop(), Some(ch('k')));
        assert_eq!(parser.pop(), None);
    }

    #[test]
    fn bracketed_paste_stall_mid_terminator_preserves_match_progress() {
        let mut parser = Parser::new();
        let now = Instant::now();
        parser.feed(b"\x1b[200~data\x1b[201", now);
        assert!(parser.is_discarding());

        let later = now + DISCARD_STALL_TIMEOUT;
        parser.flush_expired(later);
        assert_eq!(parser.take_error(), Some(InputError::UnterminatedPaste));
        assert!(parser.is_discarding());

        // `~` completes the end marker cleanly without leaking `~`.
        parser.feed(b"~k", later);
        assert!(!parser.is_discarding());
        assert_eq!(parser.pop(), Some(ch('k')));
        assert_eq!(parser.pop(), None);
    }

    #[test]
    fn is_discarding_matches_only_payload_discard_states() {
        let mut parser = Parser::new();
        let now = Instant::now();
        assert!(!parser.is_discarding());

        parser.feed(b"\x1b", now);
        assert!(!parser.is_discarding());
        parser.feed(b"]", now);
        assert!(!parser.is_discarding()); // MaybeString
        parser.feed(b"0", now);
        assert!(parser.is_discarding()); // DiscardString (OSC)
        parser.feed(b"\x07", now);
        assert!(!parser.is_discarding());

        parser.feed(b"\x1b[1;5", now);
        assert!(!parser.is_discarding()); // normal CSI
        parser.feed(b"A", now);
        assert!(!parser.is_discarding());
        let _ = parser.pop();

        parser.feed(b"\x1b[200~", now);
        assert!(parser.is_discarding()); // BracketedPaste
        parser.feed(b"\x1b[201~", now);
        assert!(!parser.is_discarding());
    }
}
