//! The main button of the details page. While the app updates it shrinks into a round stop
//! control with the progress ring.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use app_manager_core::i18n::gettext;
use gtk::glib;

use crate::utils::ui_utils::WithClasses;
use crate::utils::update_indicator::{UpdateIndicator, UpdateIndicatorState};

/// What a press does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Open,
    Update,
    Clear,
}

impl Face {
    fn name(self) -> &'static str {
        match self {
            Face::Open => "open",
            Face::Update => "update",
            Face::Clear => "clear",
        }
    }
}

pub struct ActionButton {
    /// Keeps the pill's size, so the buttons beside it never move.
    pub slot: gtk::Stack,
    pub pill: gtk::Button,
    pub stop: gtk::Button,
    labels: gtk::Stack,
    stop_face: gtk::Overlay,
    ring: RefCell<Option<UpdateIndicator>>,
    morph: adw::TimedAnimation,
    round: Rc<Cell<bool>>,
}

impl ActionButton {
    /// `widths` keeps it as wide as the other pills, whatever their labels say.
    pub fn new(widths: &gtk::SizeGroup) -> Self {
        let labels = gtk::Stack::builder().hhomogeneous(true).build();
        for (face, label) in [
            (Face::Open, gettext("Open")),
            (Face::Update, gettext("Update")),
            (Face::Clear, gettext("Clear")),
        ] {
            labels.add_named(&gtk::Label::new(Some(&label)), Some(face.name()));
        }
        let pill = gtk::Button::builder()
            .child(&labels)
            .build()
            .with_classes(["pill", "open-button"]);
        widths.add_widget(&pill);

        // A plain square: some themes draw the stop icon inside a circle, which would double
        // the ring.
        let stop_mark = gtk::Box::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build()
            .with_classes(["details-stop-mark"]);
        let stop_face = gtk::Overlay::builder().child(&stop_mark).build();
        // Shrinks into the middle of the pill's place.
        let stop = gtk::Button::builder()
            .child(&stop_face)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build()
            .with_classes(["details-round-button"]);

        let slot = gtk::Stack::builder()
            .hhomogeneous(true)
            .vhomogeneous(true)
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        slot.add_child(&pill);
        slot.add_child(&stop);

        let target = adw::CallbackAnimationTarget::new(glib::clone!(
            #[weak]
            stop,
            move |width| stop.set_width_request(width.round() as i32)
        ));
        let morph = adw::TimedAnimation::builder()
            .widget(&slot)
            .duration(250)
            .easing(adw::Easing::EaseOutCubic)
            .target(&target)
            .build();
        let round = Rc::new(Cell::new(false));
        morph.connect_done(glib::clone!(
            #[weak]
            slot,
            #[weak]
            pill,
            #[weak]
            stop,
            #[strong]
            round,
            move |_| {
                if round.get() {
                    stop.set_width_request(-1);
                } else {
                    // The crossfade draws the stop button live, so it keeps its pill shape and
                    // empty face. set_round resets both.
                    slot.set_visible_child(&pill);
                }
            }
        ));
        ActionButton {
            slot,
            pill,
            stop,
            labels,
            stop_face,
            ring: RefCell::default(),
            morph,
            round,
        }
    }

    pub fn is_morphing(&self) -> bool {
        self.morph.state() == adw::AnimationState::Playing
    }

    pub fn set_face(&self, face: Face) {
        self.labels.set_visible_child_name(face.name());
    }

    pub fn set_progress(&self, progress: Option<Rc<UpdateIndicatorState>>) {
        let ring = progress.map(|progress| {
            // Ring only: the stop mark takes the center.
            let ring = UpdateIndicator::new(progress, true);
            ring.set_pixel_size(32);
            ring.set_halign(gtk::Align::Center);
            ring.set_valign(gtk::Align::Center);
            self.stop_face.add_overlay(&ring);
            ring
        });
        if let Some(old) = self.ring.replace(ring) {
            self.stop_face.remove_overlay(&old);
        }
    }

    /// Only on the edge: progress arrives many times per second.
    pub fn set_round(&self, round: bool) {
        if self.round.replace(round) == round {
            return;
        }
        let stop = &self.stop;
        let mut width = match stop.width_request() {
            requested if requested > 0 => requested,
            _ => stop.width(),
        };
        self.morph.pause();
        stop.set_width_request(-1);
        let pill_width = self.slot.width();
        if !self.slot.is_mapped() || pill_width <= 0 {
            // A page built during an update (or a rebuild) starts in place.
            self.stop_face.set_opacity(1.0);
            let shown = if round { stop } else { &self.pill };
            self.slot.set_visible_child(shown);
            return;
        }
        let (_, round_width, _, _) = stop.measure(gtk::Orientation::Horizontal, -1);
        // The ring and the stop mark have no place in the growing pill.
        self.stop_face.set_opacity(if round { 1.0 } else { 0.0 });
        if round && self.slot.visible_child().as_ref() != Some(stop.upcast_ref()) {
            width = pill_width;
            stop.set_width_request(width);
            self.slot.set_visible_child(stop);
        }
        self.morph.set_value_from(width.into());
        let target = if round { round_width } else { pill_width };
        self.morph.set_value_to(target.into());
        self.morph.play();
    }
}
