//! Slides the rows of a list from their old to their new place after a rebuild. A row is
//! known by its app id, which has to survive app updates.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{glib, graphene, gsk};

const APP_ID: &str = "app-id";
const DURATION: u32 = 500;

pub fn set_app_id(row: &impl IsA<gtk::Widget>, id: &str) {
    // SAFETY: APP_ID only ever holds a String.
    unsafe { row.set_data(APP_ID, id.to_owned()) };
}

fn app_id(row: &gtk::Widget) -> Option<String> {
    // SAFETY: as above, and the value is copied at once.
    unsafe { row.data::<String>(APP_ID).map(|id| id.as_ref().clone()) }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct AnimatedAppView {
        pub items: OnceCell<gtk::Widget>,
        /// Widgets whose children are animated. Positions are compared in items, so rows can
        /// slide between nested lists (list view groups).
        pub containers: OnceCell<Vec<gtk::Widget>>,
        pub previous_positions: RefCell<HashMap<String, (f32, f32)>>,
        pub offsets: RefCell<HashMap<String, (f32, f32)>>,
        pub animation: OnceCell<adw::TimedAnimation>,
        pub progress: Cell<f64>,
        pub reorder_pending: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AnimatedAppView {
        const NAME: &'static str = "AppManagerAnimatedAppView";
        type Type = super::AnimatedAppView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for AnimatedAppView {
        fn dispose(&self) {
            if let Some(items) = self.items.get()
                && items.parent().as_ref() == Some(self.obj().upcast_ref())
            {
                items.unparent();
            }
        }
    }

    impl WidgetImpl for AnimatedAppView {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            self.items().request_mode()
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            self.items().measure(orientation, for_size)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            // Back to the containers' natural allocations before this frame's transforms.
            // Moving allocations also keeps pointer picking and focus outlines on the rows.
            for container in self.containers.get().expect("set in new") {
                container.queue_allocate();
            }
            let items = self.items();
            items.allocate(width, height, baseline, None);

            if !adw::is_animations_enabled(&*self.obj()) {
                self.animation().skip();
                self.forget();
                return;
            }

            let start = self.reorder_pending.replace(false);
            for (id, row) in self.tracked_rows() {
                let Some(bounds) = row.compute_bounds(items) else {
                    continue;
                };
                if start && let Some(&(x, y)) = self.previous_positions.borrow().get(&id) {
                    let (dx, dy) = (x - bounds.x(), y - bounds.y());
                    if dx.abs() > 0.5 || dy.abs() > 0.5 {
                        self.offsets.borrow_mut().insert(id.clone(), (dx, dy));
                    }
                }
                let Some((dx, dy)) = self.offsets.borrow().get(&id).copied() else {
                    continue;
                };
                let remaining = if start {
                    1.0
                } else {
                    (1.0 - self.progress.get()) as f32
                };
                // The transform is relative to the row's own list.
                let local = row.parent().and_then(|list| row.compute_bounds(&list));
                let (x, y) = local.map_or((0.0, 0.0), |local| (local.x(), local.y()));
                let origin = graphene::Point::new(x + dx * remaining, y + dy * remaining);
                row.allocate(
                    bounds.width() as i32,
                    bounds.height() as i32,
                    -1,
                    Some(gsk::Transform::new().translate(&origin)),
                );
            }
            self.previous_positions.borrow_mut().clear();
            if start && !self.offsets.borrow().is_empty() {
                self.animation().play();
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().snapshot_child(self.items(), snapshot);
        }

        fn unmap(&self) {
            self.animation().skip();
            self.forget();
            self.parent_unmap();
        }
    }

    impl AnimatedAppView {
        pub fn items(&self) -> &gtk::Widget {
            self.items.get().expect("set in new")
        }

        pub fn animation(&self) -> &adw::TimedAnimation {
            self.animation.get().expect("set in new")
        }

        pub fn forget(&self) {
            self.previous_positions.borrow_mut().clear();
            self.offsets.borrow_mut().clear();
            self.reorder_pending.set(false);
        }

        pub fn tracked_rows(&self) -> Vec<(String, gtk::Widget)> {
            let mut rows = Vec::new();
            for container in self.containers.get().expect("set in new") {
                let mut next = container.first_child();
                while let Some(row) = next {
                    next = row.next_sibling();
                    if let Some(id) = app_id(&row) {
                        rows.push((id, row));
                    }
                }
            }
            rows
        }
    }
}

glib::wrapper! {
    pub struct AnimatedAppView(ObjectSubclass<imp::AnimatedAppView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl AnimatedAppView {
    pub fn new(items: &impl IsA<gtk::Widget>, containers: Vec<gtk::Widget>) -> Self {
        let view: Self = glib::Object::new();
        let imp = view.imp();
        let _ = imp.items.set(items.clone().upcast());
        let _ = imp.containers.set(containers);
        imp.progress.set(1.0);
        items.set_parent(&view);

        let target = adw::CallbackAnimationTarget::new(glib::clone!(
            #[weak]
            view,
            move |value| {
                view.imp().progress.set(value);
                view.queue_allocate();
            }
        ));
        let animation = adw::TimedAnimation::new(&view, 0.0, 1.0, DURATION, target);
        animation.set_easing(adw::Easing::EaseOutCubic);
        animation.connect_done(glib::clone!(
            #[weak]
            view,
            move |_| {
                view.imp().offsets.borrow_mut().clear();
                view.queue_allocate();
            }
        ));
        let _ = imp.animation.set(animation);
        view
    }

    /// Call before replacing the rows.
    pub fn begin_reorder(&self, enabled: bool) {
        let imp = self.imp();
        if !enabled {
            imp.animation().reset();
            imp.forget();
            self.queue_allocate();
            return;
        }
        // Several refreshes can arrive before the next allocation. Keep the last visible
        // positions, new rows have none yet.
        if imp.reorder_pending.get() {
            return;
        }
        let mut positions = HashMap::new();
        if self.is_mapped() && adw::is_animations_enabled(self) {
            for (id, row) in imp.tracked_rows() {
                if let Some(bounds) = row.compute_bounds(imp.items()) {
                    positions.insert(id, (bounds.x(), bounds.y()));
                }
            }
        }
        imp.animation().reset();
        imp.offsets.borrow_mut().clear();
        imp.reorder_pending.set(!positions.is_empty());
        imp.previous_positions.replace(positions);
    }
}
