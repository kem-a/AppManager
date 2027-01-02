//! Per-app update progress, drawn by an animated gtk::Svg (GTK 4.22).

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use adw::subclass::prelude::*;
use app_manager_core::warning;
use gtk::{gio, glib, graphene};

pub const DISMISS_DURATION: u32 = 350;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Waiting,
    Checking,
    Downloading {
        received: i64,
        total: i64,
    },
    Installing,
    Failed,
}

/// Handlers that live as long as their owner. They take their widgets as weak references.
#[derive(Default)]
struct Handlers(RefCell<Vec<Rc<dyn Fn()>>>);

impl Handlers {
    fn add(&self, handler: impl Fn() + 'static) {
        self.0.borrow_mut().push(Rc::new(handler));
    }

    fn call(&self) {
        let handlers = self.0.borrow().clone();
        for handler in handlers {
            handler();
        }
    }
}

/// One update's lifecycle, shared by the app list and the details page.
#[derive(Default)]
pub struct UpdateIndicatorState {
    phase: Cell<Phase>,
    message: RefCell<Option<String>>,
    /// The monotonic time the dismissal started.
    dismissing: Cell<Option<i64>>,
    finished: Cell<bool>,
    changed: Handlers,
    dismissed: Handlers,
}

impl UpdateIndicatorState {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }

    pub fn phase(&self) -> Phase {
        self.phase.get()
    }

    pub fn message(&self) -> Option<String> {
        self.message.borrow().clone()
    }

    pub fn dismissing(&self) -> bool {
        self.dismissing.get().is_some()
    }

    /// The dismissal is over.
    pub fn finished(&self) -> bool {
        self.finished.get()
    }

    pub fn connect_changed(&self, handler: impl Fn() + 'static) {
        self.changed.add(handler);
    }

    pub fn connect_dismissed(&self, handler: impl Fn() + 'static) {
        self.dismissed.add(handler);
    }

    /// A failure stays visible until another check or update replaces it.
    pub fn is_terminal(&self) -> bool {
        self.phase() == Phase::Failed || self.dismissing()
    }

    /// A success needs no badge: the ring collapses while the row leaves the pending group.
    pub fn dismiss(self: &Rc<Self>) {
        if self.dismissing() {
            return;
        }
        self.dismissing.set(Some(glib::monotonic_time()));
        self.changed.call();
        let state = self.clone();
        let duration = Duration::from_millis(DISMISS_DURATION.into());
        glib::timeout_add_local_once(duration, move || {
            state.finished.set(true);
            state.changed.call();
            state.dismissed.call();
        });
    }

    pub fn show_phase(&self, phase: Phase, message: Option<&str>) {
        let same = std::mem::discriminant(&self.phase()) == std::mem::discriminant(&phase);
        // Finalization and registry refreshes must not replay the failure badge.
        if same && self.is_terminal() {
            if message.is_some() && message != self.message.borrow().as_deref() {
                self.message.replace(message.map(str::to_owned));
                self.changed.call();
            }
            return;
        }
        self.phase.set(phase);
        self.message.replace(message.map(str::to_owned));
        self.changed.call();
    }
}

/// The states of update-progress.svg: waiting, checking, downloading, p1 to p20 (the rim filled
/// in steps of 5%), installing, failed. update-ring.svg has the same ones without the center
/// glyphs.
fn svg_state(phase: Phase) -> u32 {
    const DOWNLOADING: u32 = 2;
    const STEPS: i64 = 20;
    match phase {
        Phase::Waiting => 0,
        Phase::Checking => 1,
        Phase::Downloading { received, total } if total > 0 => {
            DOWNLOADING + (received.clamp(0, total) * STEPS / total) as u32
        }
        Phase::Downloading { .. } => DOWNLOADING,
        Phase::Installing => 23,
        Phase::Failed => 24,
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct UpdateIndicator {
        pub status: OnceCell<Rc<UpdateIndicatorState>>,
        pub image: gtk::Image,
        pub svg: OnceCell<gtk::Svg>,
        pub ring_only: Cell<bool>,
        pub dismiss_animation: OnceCell<adw::TimedAnimation>,
        pub display_scale: Cell<f64>,
        pub dismissal_started: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for UpdateIndicator {
        const NAME: &'static str = "AppManagerUpdateIndicator";
        type Type = super::UpdateIndicator;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for UpdateIndicator {}
    impl BinImpl for UpdateIndicator {}

    impl WidgetImpl for UpdateIndicator {
        fn realize(&self) {
            self.parent_realize();
            self.start_playing();
        }

        fn map(&self) {
            self.parent_map();
            self.obj().sync_state();
        }

        fn unmap(&self) {
            self.parent_unmap();
            self.dismissal_started.set(false);
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let scale = self.display_scale.get() as f32;
            if scale <= 0.0 {
                return;
            }
            let (cx, cy) = (
                self.obj().width() as f32 / 2.0,
                self.obj().height() as f32 / 2.0,
            );
            snapshot.save();
            snapshot.translate(&graphene::Point::new(cx, cy));
            snapshot.scale(scale, scale);
            snapshot.translate(&graphene::Point::new(-cx, -cy));
            self.parent_snapshot(snapshot);
            snapshot.restore();
        }
    }

    impl UpdateIndicator {
        // A state set before playback is lost when the SVG timeline starts, so the paintable
        // is created on the first realize, in the current state.
        fn start_playing(&self) {
            if self.svg.get().is_none() {
                let name = if self.ring_only.get() {
                    "update-ring.svg"
                } else {
                    "update-progress.svg"
                };
                let Some(svg) = self.load_svg(name) else {
                    return;
                };
                self.image.set_paintable(Some(&svg));
                let _ = self.svg.set(svg);
            }
            if let (Some(svg), Some(clock)) = (self.svg.get(), self.obj().frame_clock()) {
                svg.set_frame_clock(&clock);
                svg.play();
            }
        }

        fn load_svg(&self, name: &str) -> Option<gtk::Svg> {
            let path = format!("/com/github/AppManager/{name}");
            let data = gio::resources_lookup_data(&path, gio::ResourceLookupFlags::NONE)
                .inspect_err(|e| warning!("Failed to load update indicator: {e}"))
                .ok()?;
            let state = svg_state(self.status.get()?.phase());
            let text = String::from_utf8_lossy(&data)
                .replace("gpa:state='0'", &format!("gpa:state='{state}'"));
            Some(gtk::Svg::from_bytes(&glib::Bytes::from_owned(text)))
        }
    }
}

glib::wrapper! {
    pub struct UpdateIndicator(ObjectSubclass<imp::UpdateIndicator>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl UpdateIndicator {
    /// `ring_only` leaves out the glyph in the center, for a ring around a button.
    pub fn new(status: Rc<UpdateIndicatorState>, ring_only: bool) -> Self {
        let indicator: Self = glib::Object::new();
        let imp = indicator.imp();
        imp.ring_only.set(ring_only);
        imp.display_scale.set(1.0);
        imp.image.add_css_class("update-indicator");
        indicator.set_child(Some(&imp.image));
        indicator.set_can_target(false);

        let target = adw::CallbackAnimationTarget::new(glib::clone!(
            #[weak]
            indicator,
            move |value| {
                indicator.imp().display_scale.set(value);
                indicator.queue_draw();
            }
        ));
        let animation = adw::TimedAnimation::new(&indicator, 1.0, 0.0, DISMISS_DURATION, target);
        animation.set_easing(adw::Easing::EaseInCubic);
        let _ = imp.dismiss_animation.set(animation);

        status.connect_changed(glib::clone!(
            #[weak]
            indicator,
            move || indicator.sync_state()
        ));
        let _ = imp.status.set(status);
        indicator.sync_state();
        indicator
    }

    pub fn status(&self) -> &Rc<UpdateIndicatorState> {
        self.imp().status.get().expect("set in new")
    }

    pub fn set_pixel_size(&self, size: i32) {
        self.imp().image.set_pixel_size(size);
    }

    fn sync_state(&self) {
        let imp = self.imp();
        let status = self.status();
        if let Some(svg) = imp.svg.get() {
            svg.set_state(svg_state(status.phase()));
        }
        self.set_tooltip_text(status.message().as_deref());
        let finished = status.finished.get();
        self.set_visible(!finished);

        let animation = imp.dismiss_animation.get().expect("set in new");
        match status.dismissing.get() {
            None => {
                animation.reset();
                imp.display_scale.set(1.0);
                imp.dismissal_started.set(false);
            }
            Some(started_at) => {
                if !finished && self.is_mapped() && !imp.dismissal_started.replace(true) {
                    // A details page opened during the dismissal joins the same timeline.
                    let elapsed = (glib::monotonic_time() - started_at) as f64 / 1000.0;
                    let duration = f64::from(DISMISS_DURATION);
                    let t = (elapsed / duration).min(1.0);
                    animation.set_value_from(1.0 - t.powi(3));
                    animation.set_duration((duration - elapsed).max(1.0) as u32);
                    animation.play();
                }
            }
        }
        self.queue_draw();
    }
}
