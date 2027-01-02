//! Identity grants require a matched component, unlike display-only metadata.

use gio::prelude::*;

use crate::debug;
use crate::markup::{self, Event};
use crate::util;

pub struct AppStreamIdentity {
    desktop: String,
    app_name: String,
    best: Match,
}

#[derive(Default)]
struct Match {
    score: i32,
    id: Option<String>,
    ambiguous: bool,
}

#[derive(Default)]
struct Component {
    id: Option<String>,
    name: Option<String>,
    launchables: Vec<String>,
}

fn stem(id: &str) -> &str {
    id.strip_suffix(".desktop").unwrap_or(id)
}

fn is_component(element: &str) -> bool {
    element == "component" || element == "application"
}

impl AppStreamIdentity {
    pub fn new(desktop: &str, app_name: Option<&str>) -> Self {
        AppStreamIdentity {
            desktop: util::basename(desktop),
            app_name: app_name.unwrap_or("").to_owned(),
            best: Match::default(),
        }
    }

    pub fn add_xml(&mut self, xml: &str) {
        // Malformed XML must grant nothing, so the whole file is parsed first.
        let events = match markup::parse(xml) {
            Ok(events) => events,
            Err(e) => {
                debug!("Ignoring invalid AppStream identity XML: {}", e.message());
                return;
            }
        };
        let parsed = self.best_match(&events);
        if parsed.score > self.best.score {
            self.best = parsed;
        } else if parsed.score > 0 && parsed.score == self.best.score {
            self.best.ambiguous |= parsed.ambiguous || self.best.id != parsed.id;
        }
    }

    pub fn matched_id(&self) -> Option<String> {
        if self.best.ambiguous {
            None
        } else {
            self.best.id.clone()
        }
    }

    fn best_match(&self, events: &[Event]) -> Match {
        let mut best = Match::default();
        let mut component = Component::default();
        let mut elements: Vec<&str> = Vec::new();
        let mut text = String::new();
        let mut localized = false;
        let mut launchable_type: Option<&str> = None;
        for event in events {
            match event {
                Event::Start { name, attributes } => {
                    elements.push(name);
                    text.clear();
                    localized = attributes.iter().any(|(name, _)| name == "xml:lang");
                    launchable_type = attributes
                        .iter()
                        .rfind(|(name, _)| name == "type")
                        .map(|(_, value)| value.as_str());
                    if is_component(name) {
                        component = Component::default();
                    }
                }
                Event::Text(content) => text.push_str(content),
                Event::End(element) => {
                    let direct = elements.len() >= 2 && is_component(elements[elements.len() - 2]);
                    let value = util::strip(&text).to_owned();
                    if direct {
                        match element.as_str() {
                            "id" => component.id = Some(value),
                            "name" if !localized => component.name = Some(value),
                            "launchable" if launchable_type == Some("desktop-id") => {
                                component.launchables.push(value);
                            }
                            _ => {}
                        }
                    }
                    if is_component(element) {
                        self.select(&component, &mut best);
                    }
                    elements.pop();
                    text.clear();
                }
            }
        }
        best
    }

    fn select(&self, component: &Component, best: &mut Match) {
        let Some(id) = component.id.as_deref().filter(|id| !id.is_empty()) else {
            return;
        };
        let score = if component.launchables.contains(&self.desktop) {
            100
        } else if stem(id) == stem(&self.desktop) {
            80
        } else if component.launchables.is_empty()
            && !self.app_name.is_empty()
            && component.name.as_ref() == Some(&self.app_name)
        {
            // A declared different desktop launchable overrides a coincidental name.
            60
        } else {
            0
        };
        if score > best.score {
            *best = Match {
                score,
                id: Some(id.to_owned()),
                ambiguous: false,
            };
        } else if score > 0 && score == best.score && best.id.as_deref() != Some(id) {
            best.ambiguous = true;
        }
    }

    pub fn add_directory(&mut self, path: &str) {
        self.add_directory_at(path, 6);
    }

    fn add_directory_at(&mut self, path: &str, depth: u32) {
        if depth == 0 {
            return;
        }
        if let Err(e) = self.read_directory(path, depth) {
            debug!(
                "Could not read AppStream identities in {path}: {}",
                e.message()
            );
        }
    }

    fn read_directory(&mut self, path: &str, depth: u32) -> Result<(), glib::Error> {
        let files = gio::File::for_path(path).enumerate_children(
            "standard::name,standard::type",
            gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
            gio::Cancellable::NONE,
        )?;
        while let Some(info) = files.next_file(gio::Cancellable::NONE)? {
            let name = info.name().to_string_lossy().into_owned();
            let child = util::build_filename(&[path, &name]);
            match info.file_type() {
                gio::FileType::Directory => self.add_directory_at(&child, depth - 1),
                gio::FileType::Regular if name.ends_with(".xml") => {
                    self.add_xml(&util::get_contents(&child)?);
                }
                _ => {}
            }
        }
        Ok(())
    }
}
