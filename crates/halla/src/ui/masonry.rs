//! Cards in columns of equal width, each card as tall as it needs, like Keep's own grid.
use gtk4::{glib, prelude::*, subclass::prelude::*};

const GAP: i32 = 12;
const COLUMN: i32 = 230;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Masonry;

    #[glib::object_subclass]
    impl ObjectSubclass for Masonry {
        const NAME: &'static str = "HallaMasonry";
        type Type = super::Masonry;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for Masonry {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() { child.unparent(); }
        }
    }

    impl WidgetImpl for Masonry {
        fn request_mode(&self) -> gtk4::SizeRequestMode { gtk4::SizeRequestMode::HeightForWidth }

        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk4::Orientation::Horizontal { return (160, COLUMN * 3 + GAP * 2, -1, -1); }
            let width = if for_size < 0 { COLUMN * 3 + GAP * 2 } else { for_size };
            let height = self.place(width, |_, _| {});
            (height, height, -1, -1)
        }

        fn size_allocate(&self, width: i32, _height: i32, _baseline: i32) {
            self.place(width, |child, a| child.size_allocate(&a, -1));
        }
    }

    impl Masonry {
        /// Put each card in the column that is shortest so far; returns the total height.
        fn place(&self, width: i32, mut each: impl FnMut(&gtk4::Widget, gtk4::Allocation)) -> i32 {
            let columns = ((width + GAP) / (COLUMN + GAP)).max(1);
            let column = (width - GAP * (columns - 1)) / columns;
            let mut heights = vec![0; columns as usize];
            let mut next = self.obj().first_child();
            while let Some(child) = next {
                next = child.next_sibling();
                if !child.should_layout() { continue; }
                // Never narrower than the card can be, or GTK complains.
                let w = column.max(child.measure(gtk4::Orientation::Horizontal, -1).0);
                let h = child.measure(gtk4::Orientation::Vertical, w).1;
                let i = (0..heights.len()).min_by_key(|&i| heights[i]).unwrap_or(0);
                each(&child, gtk4::Allocation::new(i as i32 * (column + GAP), heights[i], w, h));
                heights[i] += h + GAP;
            }
            (heights.into_iter().max().unwrap_or(0) - GAP).max(0)
        }
    }
}

glib::wrapper! {
    pub struct Masonry(ObjectSubclass<imp::Masonry>) @extends gtk4::Widget, @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Masonry {
    pub fn new() -> Self { glib::Object::new() }

    /// Show exactly these cards in this order. Cards already here stay in place, so focus and the
    /// scroll position survive.
    pub fn set_cards(&self, cards: &[gtk4::Widget]) {
        let mut next = self.first_child();
        while let Some(child) = next {
            next = child.next_sibling();
            if !cards.contains(&child) { child.unparent(); }
        }
        let mut previous: Option<gtk4::Widget> = None;
        for card in cards {
            let there = card.parent().is_some_and(|p| &p == self.upcast_ref::<gtk4::Widget>());
            if !there && card.parent().is_some() { card.unparent(); }
            if !there || card.prev_sibling() != previous { card.insert_after(self, previous.as_ref()); }
            previous = Some(card.clone());
        }
        self.queue_resize();
    }
}
