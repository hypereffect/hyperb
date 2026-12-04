//! A layout that places a widget's children in a row, like a horizontal
//! box, and starts a new line when the next child would not fit, so the row
//! needs only the width of its widest child.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk4 as gtk;

mod imp {
    use super::*;
    use std::cell::Cell;

    #[derive(Default)]
    pub struct WrapLayout {
        /// The space between children and between lines.
        pub spacing: Cell<i32>,
    }

    /// A child placed on a line, with the width it gets.
    struct Placed {
        child: gtk::Widget,
        width: i32,
    }

    impl WrapLayout {
        /// The children of `widget` placed in lines at most `width` wide.
        fn lines(&self, widget: &gtk::Widget, width: i32) -> Vec<Vec<Placed>> {
            let spacing = self.spacing.get();
            let mut lines: Vec<Vec<(gtk::Widget, i32, i32)>> = Vec::new();
            let mut used = 0;
            let mut c = widget.first_child();
            while let Some(child) = c {
                c = child.next_sibling();
                if !child.should_layout() {
                    continue;
                }
                let (min, nat, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
                match lines.last_mut() {
                    Some(line) if used + spacing + nat <= width => {
                        used += spacing + nat;
                        line.push((child, min, nat));
                    }
                    _ => {
                        used = nat;
                        lines.push(vec![(child, min, nat)]);
                    }
                }
            }
            lines
                .into_iter()
                .map(|line| {
                    // As a box does: every child gets its minimum, then the
                    // space left goes towards their natural widths (when short,
                    // each gets the same share of what it lacks), and what
                    // is still left to the children that expand.
                    let free = width - spacing * (line.len() as i32 - 1);
                    let extra = (free - line.iter().map(|(_, min, _)| min).sum::<i32>()).max(0);
                    let wanted: i32 = line.iter().map(|(_, min, nat)| nat - min).sum();
                    let given = extra.min(wanted);
                    let extra = extra - given;
                    let expand = line
                        .iter()
                        .filter(|(c, _, _)| c.compute_expand(gtk::Orientation::Horizontal))
                        .count() as i32;
                    line.into_iter()
                        .map(|(child, min, nat)| {
                            let mut width = min;
                            if wanted > 0 {
                                width += ((nat - min) as i64 * given as i64 / wanted as i64) as i32;
                            }
                            if expand > 0 && child.compute_expand(gtk::Orientation::Horizontal) {
                                width += extra / expand;
                            }
                            Placed { child, width }
                        })
                        .collect()
                })
                .collect()
        }

        /// The minimum and natural height of each line.
        fn heights(lines: &[Vec<Placed>]) -> Vec<(i32, i32)> {
            lines
                .iter()
                .map(|line| {
                    line.iter().fold((0, 0), |(min, nat), p| {
                        let (m, n, _, _) = p.child.measure(gtk::Orientation::Vertical, p.width);
                        (min.max(m), nat.max(n))
                    })
                })
                .collect()
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WrapLayout {
        const NAME: &'static str = "HbWrapLayout";
        type Type = super::WrapLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for WrapLayout {}

    impl LayoutManagerImpl for WrapLayout {
        fn request_mode(&self, _widget: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            if orientation == gtk::Orientation::Horizontal {
                let spacing = self.spacing.get();
                let (mut min, mut nat, mut n) = (0, 0, 0);
                let mut c = widget.first_child();
                while let Some(child) = c {
                    c = child.next_sibling();
                    if !child.should_layout() {
                        continue;
                    }
                    let (m, w, _, _) = child.measure(orientation, -1);
                    min = min.max(m);
                    nat += w;
                    n += 1;
                }
                (min, nat + spacing * (n - 1).max(0), -1, -1)
            } else {
                let width = if for_size < 0 { i32::MAX } else { for_size };
                let heights = Self::heights(&self.lines(widget, width));
                let gaps = self.spacing.get() * (heights.len() as i32 - 1).max(0);
                let min = heights.iter().map(|h| h.0).sum::<i32>() + gaps;
                let nat = heights.iter().map(|h| h.1).sum::<i32>() + gaps;
                (min, nat, -1, -1)
            }
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, _height: i32, _baseline: i32) {
            let spacing = self.spacing.get();
            let rtl = widget.direction() == gtk::TextDirection::Rtl;
            let lines = self.lines(widget, width);
            let mut y = 0;
            for (line, (_, height)) in lines.iter().zip(Self::heights(&lines)) {
                let mut x = 0;
                for p in line {
                    let at = if rtl { width - x - p.width } else { x };
                    p.child
                        .size_allocate(&gtk::Allocation::new(at, y, p.width, height), -1);
                    x += p.width + spacing;
                }
                y += height + spacing;
            }
        }
    }
}

glib::wrapper! {
    pub struct WrapLayout(ObjectSubclass<imp::WrapLayout>)
        @extends gtk::LayoutManager;
}

impl WrapLayout {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_spacing(&self, spacing: i32) {
        if self.imp().spacing.replace(spacing) != spacing {
            self.layout_changed();
        }
    }
}
