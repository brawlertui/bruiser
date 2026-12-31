/// A size in terminal cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub width: u16,
    pub height: u16,
}

impl Size {
    pub const fn new(width: u16, height: u16) -> Self {
        Self { width, height }
    }
}

/// A rectangle in terminal cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub const fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn from_size(size: Size) -> Self {
        Self::new(0, 0, size.width, size.height)
    }

    pub const fn right(self) -> u16 {
        self.x.saturating_add(self.width)
    }

    pub const fn bottom(self) -> u16 {
        self.y.saturating_add(self.height)
    }

    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub const fn contains(self, x: u16, y: u16) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// Cut off the top `height` rows. Returns the top part and the rest.
    ///
    /// The two parts always cover the whole rectangle. If it is too short, the
    /// top part takes all of it and the rest is empty.
    pub fn split_top(self, height: u16) -> (Self, Self) {
        let height = height.min(self.height);
        (
            Self { height, ..self },
            Self {
                y: self.y.saturating_add(height),
                height: self.height - height,
                ..self
            },
        )
    }

    /// Cut off the left `width` columns. Returns the left part and the rest.
    ///
    /// The two parts always cover the whole rectangle. If it is too narrow, the
    /// left part takes all of it and the rest is empty.
    pub fn split_left(self, width: u16) -> (Self, Self) {
        let width = width.min(self.width);
        (
            Self { width, ..self },
            Self {
                x: self.x.saturating_add(width),
                width: self.width - width,
                ..self
            },
        )
    }

    pub fn intersection(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        Self {
            x,
            y,
            width: right.saturating_sub(x),
            height: bottom.saturating_sub(y),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contains_is_half_open() {
        let rect = Rect::new(2, 3, 4, 2);
        assert!(rect.contains(2, 3));
        assert!(rect.contains(5, 4));
        assert!(!rect.contains(6, 4));
        assert!(!rect.contains(5, 5));
    }

    #[test]
    fn intersection_clips_to_the_overlap() {
        let a = Rect::new(0, 0, 10, 4);
        let b = Rect::new(8, 2, 10, 4);
        assert_eq!(a.intersection(b), Rect::new(8, 2, 2, 2));
    }

    #[test]
    fn intersection_of_separate_rects_is_empty() {
        let a = Rect::new(0, 0, 2, 2);
        let b = Rect::new(4, 4, 2, 2);
        assert!(a.intersection(b).is_empty());
    }

    #[test]
    fn splits_share_out_every_cell() {
        let rect = Rect::new(2, 3, 10, 6);
        assert_eq!(
            rect.split_top(2),
            (Rect::new(2, 3, 10, 2), Rect::new(2, 5, 10, 4))
        );
        assert_eq!(
            rect.split_left(4),
            (Rect::new(2, 3, 4, 6), Rect::new(6, 3, 6, 6))
        );
    }

    #[test]
    fn splits_beyond_the_edge_leave_an_empty_rest() {
        let rect = Rect::new(2, 3, 10, 6);
        let (top, rest) = rect.split_top(u16::MAX);
        assert_eq!(top, rect);
        assert!(rest.is_empty());
        let (left, rest) = rect.split_left(u16::MAX);
        assert_eq!(left, rect);
        assert!(rest.is_empty());
        assert!(rect.split_top(0).0.is_empty());
        let (a, b) = Rect::default().split_left(3);
        assert!(a.is_empty() && b.is_empty());
    }
}
