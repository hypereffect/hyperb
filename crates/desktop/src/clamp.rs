//! A container that gives its one child at most a given width and centers it,
//! keeping some space from its edges while there is room for it.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk4 as gtk;

mod imp {
    use super::*;
    use std::cell::Cell;

    #[derive(Default)]
    pub struct Clamp {
        pub max_width: Cell<i32>,
        /// The space kept on each side of the child, which shrinks first
        /// when the clamp itself gets narrower.
        pub padding: Cell<i32>,
    }

    impl Clamp {
        /// The width the child gets and the space on each side of it when
        /// the clamp is `width` wide. The padding shrinks with the clamp, so
        /// the child keeps the room it needs instead of overflowing.
        fn fit(&self, width: i32, min_width: i32) -> (i32, i32) {
            let max = self.max_width.get().max(1);
            let total = width.min(max);
            let padding = (self.padding.get() * total / max).min((total - min_width).max(0) / 2);
            ((total - 2 * padding).max(min_width), padding)
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Clamp {
        const NAME: &'static str = "HbClamp";
        type Type = super::Clamp;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Clamp {
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
        }
    }

    impl WidgetImpl for Clamp {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            self.obj()
                .first_child()
                .map_or(gtk::SizeRequestMode::ConstantSize, |c| c.request_mode())
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let Some(child) = self.obj().first_child() else {
                return (0, 0, -1, -1);
            };
            let max = self.max_width.get();
            if orientation == gtk::Orientation::Horizontal {
                let (min, nat, _, _) = child.measure(orientation, for_size);
                let nat = nat + 2 * self.padding.get();
                (min, nat.min(max).max(min), -1, -1)
            } else {
                let (min_w, _, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
                let w = if for_size < 0 {
                    -1
                } else {
                    self.fit(for_size.min(max), min_w).0
                };
                let (min, nat, _, _) = child.measure(orientation, w);
                (min, nat, -1, -1)
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let Some(child) = self.obj().first_child() else {
                return;
            };
            let (min_w, _, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
            let (w, padding) = self.fit(width, min_w);
            let x = ((width - w - 2 * padding) / 2).max(0) + padding;
            let at =
                gtk::gsk::Transform::new().translate(&gtk::graphene::Point::new(x as f32, 0.0));
            child.allocate(w, height, baseline, Some(at));
        }
    }
}

glib::wrapper! {
    pub struct Clamp(ObjectSubclass<imp::Clamp>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Clamp {
    pub fn new(max_width: i32, child: &impl IsA<gtk::Widget>) -> Self {
        Self::with_padding(max_width, 0, child)
    }

    /// A clamp that keeps `padding` between its child and its edges while it
    /// is wide enough, and takes less of it as it gets narrower.
    pub fn with_padding(max_width: i32, padding: i32, child: &impl IsA<gtk::Widget>) -> Self {
        let c: Self = glib::Object::new();
        let imp = c.imp();
        imp.max_width.set(max_width);
        imp.padding.set(padding);
        child.set_parent(&c);
        c.set_hexpand(true);
        c
    }
}
