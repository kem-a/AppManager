//! AppHub's MetaInfo rules, checked before a submission so AppHub's CI does not fail it. Ported from
//! AppHub catalog/appstream.ts, schema.ts and category-registry.ts (upstream 8bed4c64, 2026-12-13;
//! now in pipeline/).
//! Nothing AppHub accepts may be refused here: rules that cannot be ported exactly (the SPDX license
//! list, Intl locale canonicalization) are checked loosely.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::error::{Error, Kind, Result};
use crate::github_client::submission_json;
use crate::i18n::{gettext, i18n_f};
use crate::json::Object;
use crate::markup::{self, Event};
use crate::util::{self, regex_match_simple};

const MAIN_CATEGORIES: [&str; 14] = [
    "AudioVideo",
    "Audio",
    "Video",
    "Development",
    "Education",
    "HealthFitness",
    "Game",
    "Graphics",
    "Network",
    "Office",
    "Science",
    "Settings",
    "System",
    "Utility",
];

const ADDITIONAL_CATEGORIES: &str = "
    Building Debugger IDE GUIDesigner Profiling RevisionControl Translation Calendar
    ContactManagement Database Dictionary Chart Email Finance FlowChart PDA ProjectManagement
    Presentation Spreadsheet WordProcessor 2DGraphics VectorGraphics RasterGraphics 3DGraphics
    Scanning OCR Photography Publishing Viewer TextTools DesktopSettings HardwareSettings Printing
    PackageManager Dialup InstantMessaging Chat IRCClient Feed FileTransfer HamRadio News P2P
    RemoteAccess Telephony TelephonyTools VideoConference WebBrowser WebDevelopment Midi Mixer
    Sequencer Tuner TV AudioVideoEditing Player Recorder DiscBurning ActionGame AdventureGame
    ArcadeGame BoardGame BlocksGame CardGame KidsGame LogicGame RolePlaying Shooter Simulation
    SportsGame StrategyGame LauncherStore GameTool Exercise Medication Mindfulness Nutrition
    CareProvider Sleep Art Construction Music Languages ArtificialIntelligence Astronomy Biology
    Chemistry ComputerScience DataVisualization Economy Electricity Geography Geology Geoscience
    History Humanities ImageProcessing Literature Maps Math NumericalAnalysis MedicalSoftware Physics
    Robotics Spirituality Sports ParallelComputing Amusement Archiving Compression Electronics
    Emulator Engineering FileTools FileManager TerminalEmulator Filesystem Monitor Security
    Accessibility Calculator Clock TextEditor Documentation Adult Core KDE COSMIC GNOME LXQt XFCE DDE
    GTK Qt Motif Java ConsoleOnly";

const METADATA_LICENSES: [&str; 14] = [
    "0BSD",
    "BSL-1.0",
    "CC0-1.0",
    "CC-BY-3.0",
    "CC-BY-4.0",
    "CC-BY-SA-3.0",
    "CC-BY-SA-4.0",
    "FSFAP",
    "FSFUL",
    "FTL",
    "GFDL-1.1",
    "GFDL-1.2",
    "GFDL-1.3",
    "MIT",
];

const LINK_TYPES: [&str; 7] = [
    "bugtracker",
    "help",
    "contact",
    "donation",
    "translate",
    "contribute",
    "faq",
];

enum Node {
    Element(Element),
    Text(String),
}

#[derive(Default)]
struct Element {
    name: String,
    attributes: Vec<(String, String)>,
    children: Vec<Node>,
}

impl Element {
    fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|child| match child {
            Node::Element(element) => Some(element),
            Node::Text(_) => None,
        })
    }

    fn all<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a Element> {
        self.elements().filter(move |element| element.name == tag)
    }

    fn first(&self, tag: &str) -> Option<&Element> {
        self.elements().find(|element| element.name == tag)
    }

    // A repeated group becomes an array in AppHub's parser, which then reads none of it.
    fn only(&self, tag: &str) -> Option<&Element> {
        let mut found = self.elements().filter(|element| element.name == tag);
        let element = found.next();
        if found.next().is_some() {
            None
        } else {
            element
        }
    }

    // Direct text, trimmed as AppHub's parser trims it.
    fn value(&self) -> String {
        let text: String = self
            .children
            .iter()
            .filter_map(|child| {
                if let Node::Text(text) = child {
                    Some(text.as_str())
                } else {
                    None
                }
            })
            .collect();
        util::strip(&text).to_owned()
    }

    fn has_text(&self) -> bool {
        self.children.iter().any(|child| match child {
            Node::Text(text) => !blank(text),
            Node::Element(element) => element.has_text(),
        })
    }
}

fn parse(xml: &str) -> Result<Element> {
    let events = markup::parse(xml)
        .map_err(|e| invalid(i18n_f("The MetaInfo is not valid XML: %s", &[e.message()])))?;
    let mut stack = vec![Element::default()];
    for event in events {
        match event {
            Event::Start { name, attributes } => {
                stack.push(Element {
                    name,
                    attributes,
                    children: Vec::new(),
                });
            }
            Event::Text(text) => {
                if let Some(element) = stack.last_mut() {
                    element.children.push(Node::Text(text));
                }
            }
            Event::End(_) => {
                if let Some(element) = stack.pop()
                    && let Some(parent) = stack.last_mut()
                {
                    parent.children.push(Node::Element(element));
                }
            }
        }
    }
    Ok(stack.pop().unwrap_or_default())
}

// JavaScript's trim() counts Unicode spaces, so a no-break space alone is blank there too.
fn blank(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

fn invalid(message: String) -> Error {
    Error::new(Kind::Io(gio::IOErrorEnum::InvalidData), message)
}

fn fail<T>(message: String) -> Result<T> {
    Err(invalid(message))
}

fn missing(field: &str) -> Error {
    invalid(i18n_f("The MetaInfo is missing: %s", &[field]))
}

fn repeated(field: &str, value: &str) -> Error {
    invalid(i18n_f("The MetaInfo repeats %s: %s", &[field, value]))
}

fn more_than(limit: usize, field: &str) -> Error {
    invalid(i18n_f(
        "The MetaInfo has more than %d %s.",
        &[&limit.to_string(), field],
    ))
}

fn is_https(url: &str) -> bool {
    glib::Uri::parse(url, glib::UriFlags::PARSE_RELAXED).is_ok_and(|uri| {
        uri.scheme().eq_ignore_ascii_case("https")
            && uri.host().is_some_and(|host| !host.is_empty())
    })
}

pub fn check(xml: &str) -> Result<()> {
    let component = read(xml)?;
    check_fields(&component, xml)?;
    let categories = categories_of(&component);
    if categories.is_empty() {
        return fail(gettext(
            "The MetaInfo lists no categories. AppHub needs them there and does not read the app’s .desktop file.",
        ));
    }
    check_category_list(&categories)
}

// The one component of a MetaInfo file.
fn read(xml: &str) -> Result<Element> {
    if regex_match_simple("(?i)<!DOCTYPE|<!ENTITY", xml) {
        return fail(gettext(
            "The MetaInfo must not contain DOCTYPE or ENTITY declarations.",
        ));
    }
    let document = parse(xml)?;
    if document.first("components").is_some() {
        return fail(gettext(
            "AppHub needs one MetaInfo file, not an AppStream collection.",
        ));
    }
    document
        .children
        .into_iter()
        .find_map(|child| match child {
            Node::Element(element) if element.name == "component" => Some(element),
            _ => None,
        })
        .filter(|component| component.attribute("type") == Some("desktop-application"))
        .ok_or_else(|| {
            invalid(gettext(
                "The MetaInfo must describe one component of type desktop-application.",
            ))
        })
}

// Everything but the categories.
fn check_fields(component: &Element, xml: &str) -> Result<()> {
    for (old, new) in [
        ("developer_name", "developer/name"),
        ("mimetypes", "provides/mediatype"),
    ] {
        if component.first(old).is_some() {
            return fail(i18n_f(
                "AppHub does not accept %s in the MetaInfo. Use %s.",
                &[old, new],
            ));
        }
    }

    let license = component
        .first("metadata_license")
        .ok_or_else(|| missing("metadata_license"))?
        .value();
    if !spdx_ok(&license, true) {
        return fail(i18n_f(
            "AppHub cannot redistribute MetaInfo under %s. Use a metadata_license such as CC0-1.0 or MIT.",
            &[&license],
        ));
    }

    check_descriptions(xml)?;
    text_field(component.all("name"), "name", 100)?;
    text_field(component.all("summary"), "summary", 200)?;
    let developer = component.only("developer");
    text_field(
        developer.iter().flat_map(|d| d.all("name")),
        "developer/name",
        100,
    )?;

    let license = component
        .first("project_license")
        .map(Element::value)
        .unwrap_or_default();
    let license = match license.split_once('=') {
        Some((name, _)) if license.starts_with("LicenseRef-") => name,
        _ => license.as_str(),
    };
    if license.is_empty() {
        return Err(missing("project_license"));
    }
    if license.chars().count() > 100 || !spdx_ok(license, false) {
        return fail(i18n_f(
            "The MetaInfo project_license is not a valid SPDX expression: %s",
            &[license],
        ));
    }

    check_urls(component.all("url"))?;
    if let Some(keywords) = component.only("keywords") {
        check_keywords(keywords)?;
    }

    let mut seen = HashSet::new();
    for mediatype in component
        .only("provides")
        .iter()
        .flat_map(|p| p.all("mediatype"))
    {
        let value = mediatype.value();
        if !mediatype.attributes.is_empty() || value.is_empty() {
            continue;
        }
        if !regex_match_simple(
            "(?i)^[a-z0-9][a-z0-9!#$&^_.+-]*/[a-z0-9][a-z0-9!#$&^_.+-]*$",
            &value,
        ) {
            return fail(i18n_f(
                "The MetaInfo mediatype %s is not a valid MIME type.",
                &[&value],
            ));
        }
        if !seen.insert(util::down(&value)) {
            return Err(repeated("mediatype", &value));
        }
    }
    if seen.len() > 100 {
        return Err(more_than(100, "mediatype"));
    }
    Ok(())
}

// AppHub drops a category element that carries attributes.
fn categories_of(component: &Element) -> Vec<String> {
    component
        .only("categories")
        .iter()
        .flat_map(|group| group.all("category"))
        .filter(|category| category.attributes.is_empty())
        .map(Element::value)
        .filter(|category| !category.is_empty())
        .collect()
}

/// A "manual" source from a MetaInfo that is fine but for its categories, with those of the
/// desktop file. `media` holds the overrides of a "url" source; an icon found nowhere stays empty.
/// None when the categories are fine or the desktop file has no main one either.
pub fn manual_source(
    xml: &str,
    id: &str,
    desktop_categories: Option<&str>,
    media: &Value,
) -> Result<Option<Value>> {
    let component = read(xml)?;
    check_fields(&component, xml)?;
    if check_category_list(&categories_of(&component)).is_ok() {
        return Ok(None);
    }
    let mut categories: Vec<String> = Vec::new();
    for category in desktop_categories.unwrap_or_default().split(';') {
        let category = util::strip(category).to_owned();
        if is_category(&category) && !categories.contains(&category) {
            categories.push(category);
        }
    }
    if check_category_list(&categories).is_err() {
        return Ok(None);
    }
    let text = |tag: &str| default_text(component.all(tag)).unwrap_or_default();
    let name = text("name");
    let developer = component.only("developer");
    let developer = default_text(developer.iter().flat_map(|d| d.all("name")));
    let mut metadata = Object::new();
    for (key, value) in [
        ("id", id.into()),
        ("name", name.as_str().into()),
        ("summary", text("summary").into()),
        ("description", description_blocks(&component)?),
        ("projectLicense", text("project_license").into()),
        ("developer", json!({ "name": developer })),
    ] {
        metadata.insert(key.into(), value);
    }
    metadata.extend(check_urls(component.all("url"))?);
    metadata.insert("categories".into(), categories.into());

    let https = |element: &&Element| is_https(&element.value());
    let icon = component
        .all("icon")
        .filter(|icon| icon.attribute("type") == Some("remote"))
        .find(https)
        .map(Element::value);
    let screenshots = component.only("screenshots");
    let screenshots: Vec<Value> = screenshots
        .iter()
        .flat_map(|group| group.all("screenshot"))
        .filter_map(|screenshot| {
            // AppStream's default type is "source", which AppHub itself wants spelled out.
            let source = screenshot
                .all("image")
                .filter(|image| image.attribute("type").is_none_or(|kind| kind == "source"))
                .filter(|image| image.attribute("xml:lang").is_none())
                .find(https)?;
            let caption = default_text(screenshot.all("caption"));
            let caption = caption.unwrap_or_else(|| format!("{name} screenshot"));
            Some(json!({ "caption": caption, "source": source.value() }))
        })
        .take(5)
        .collect();
    let given = |key: &str| media.get(key).cloned();
    Ok(Some(json!({
        "type": "manual",
        "metadata": metadata,
        "media": {
            "icon": given("icon").unwrap_or_else(|| icon.unwrap_or_default().into()),
            "screenshots": given("screenshots").unwrap_or_else(|| screenshots.into()),
        },
    })))
}

// The first untranslated text.
fn default_text<'a>(nodes: impl Iterator<Item = &'a Element>) -> Option<String> {
    nodes
        .filter(|node| node.attribute("xml:lang").is_none())
        .map(Element::value)
        .find(|value| !value.is_empty())
}

// The default description as AppHub stores it.
fn description_blocks(component: &Element) -> Result<Value> {
    let untranslated = |node: &&Element| node.attribute("xml:lang").is_none();
    let description = component
        .all("description")
        .find(untranslated)
        .ok_or_else(|| missing("description"))?;
    let block = |block: &Element| match block.name.as_str() {
        "p" => json!({ "type": "paragraph", "content": inline(block) }),
        name => {
            let items: Vec<_> = block.all("li").filter(untranslated).map(inline).collect();
            let kind = if name == "ul" {
                "unordered-list"
            } else {
                "ordered-list"
            };
            json!({ "type": kind, "items": items })
        }
    };
    Ok(description
        .elements()
        .filter(untranslated)
        .map(block)
        .collect())
}

fn inline(node: &Element) -> Vec<Value> {
    let mut parts: Vec<(&str, String)> = Vec::new();
    for child in &node.children {
        parts.push(match child {
            Node::Text(text) => ("text", collapse(text)),
            Node::Element(element) => {
                let kind = if element.name == "em" {
                    "emphasis"
                } else {
                    "code"
                };
                (kind, collapse(&element.value()))
            }
        });
    }
    if let Some(("text", value)) = parts.first_mut() {
        *value = value.trim_start().to_owned();
    }
    if let Some(("text", value)) = parts.last_mut() {
        *value = value.trim_end().to_owned();
    }
    parts.retain(|(_, value)| !value.is_empty());
    let part = |(kind, value)| json!({ "type": kind, "value": value });
    parts.into_iter().map(part).collect()
}

// Runs of white space as one space.
fn collapse(text: &str) -> String {
    let mut result = String::new();
    for c in text.chars() {
        if !c.is_whitespace() {
            result.push(c);
        } else if !result.ends_with(' ') {
            result.push(' ');
        }
    }
    result
}

/// The categories of a Flathub or manual source, which AppHub checks like MetaInfo ones.
pub fn check_categories(node: &Value) -> Result<()> {
    let categories: Vec<String> = submission_json::array(node)?
        .iter()
        .map(|item| item.as_str().unwrap_or_default().to_owned())
        .collect();
    check_category_list(&categories)
}

fn is_main(category: &str) -> bool {
    MAIN_CATEGORIES.contains(&category)
}

fn is_category(category: &str) -> bool {
    is_main(category)
        || ADDITIONAL_CATEGORIES
            .split_whitespace()
            .any(|c| c == category)
}

fn check_category_list(categories: &[String]) -> Result<()> {
    let mut seen = HashSet::new();
    for category in categories {
        if !is_category(category) {
            return fail(i18n_f("%s is not an AppHub category.", &[category]));
        }
        if !seen.insert(category) {
            return Err(repeated("category", category));
        }
    }
    if categories.len() > 20 {
        return Err(more_than(20, "category"));
    }
    if !categories.iter().any(|category| is_main(category)) {
        return fail(gettext(
            "AppHub needs a main category, such as Utility, Office, Graphics or Game.",
        ));
    }
    Ok(())
}

// AppHub's localizedText: the first untranslated entry is the default text.
fn localized<'a>(
    nodes: impl Iterator<Item = &'a Element>,
    field: &str,
    max: usize,
) -> Result<Option<String>> {
    let mut fallback = None;
    let mut locales = HashSet::new();
    for node in nodes {
        if node.attribute("lang").is_some() {
            return fail(i18n_f(
                "The MetaInfo uses lang on %s. AppHub needs xml:lang.",
                &[field],
            ));
        }
        let value = node.value();
        if value.is_empty() {
            continue;
        }
        if value.chars().count() > max {
            return fail(i18n_f(
                "The MetaInfo %s is longer than %d characters.",
                &[field, &max.to_string()],
            ));
        }
        match node.attribute("xml:lang") {
            None => fallback = fallback.or(Some(value)),
            Some(lang) => {
                if !locales.insert(locale_key(lang)?) {
                    return Err(repeated(field, lang));
                }
            }
        }
    }
    Ok(fallback)
}

fn text_field<'a>(nodes: impl Iterator<Item = &'a Element>, field: &str, max: usize) -> Result<()> {
    localized(nodes, field, max)?
        .map(|_| ())
        .ok_or_else(|| missing(field))
}

// Intl.getCanonicalLocales then AppHub's locale schema leave only language, script and region.
fn locale_key(lang: &str) -> Result<String> {
    let tag = util::strip(lang).replace('_', "-");
    if !regex_match_simple(
        "^[A-Za-z]{2,3}(-[A-Za-z]{4})?(-([A-Za-z]{2}|[0-9]{3}))?$",
        &tag,
    ) {
        return fail(i18n_f(
            "AppHub does not accept the MetaInfo language tag %s.",
            &[lang],
        ));
    }
    Ok(util::down(&tag))
}

// Returns them under the keys of a manual source.
fn check_urls<'a>(urls: impl Iterator<Item = &'a Element>) -> Result<Object> {
    let mut homepage = None;
    let mut repository = None;
    let mut links = HashMap::new();
    for url in urls {
        let Some(kind) = url.attribute("type") else {
            continue;
        };
        let value = url.value();
        match kind {
            "homepage" => homepage = homepage.or_else(|| Some(value.clone())),
            "vcs-browser" => repository = repository.or_else(|| Some(value.clone())),
            _ => {}
        }
        // The last link of a type wins, as in AppHub.
        if !value.is_empty() {
            links.insert(kind, value);
        }
    }
    let homepage = homepage
        .filter(|homepage| !homepage.is_empty())
        .ok_or_else(|| missing("url type=\"homepage\""))?;
    let repository = repository.filter(|repository| !repository.is_empty());
    let named = [
        ("homepage", Some(&homepage)),
        ("vcs-browser", repository.as_ref()),
    ];
    let others = LINK_TYPES.map(|kind| (kind, links.get(kind)));
    for (kind, url) in named.into_iter().chain(others) {
        if url.is_some_and(|url| !is_https(url)) {
            return fail(i18n_f("The MetaInfo %s link must use HTTPS.", &[kind]));
        }
    }
    let mut result = Object::new();
    result.insert("homepage".into(), homepage.into());
    if let Some(repository) = repository {
        result.insert("repository".into(), repository.into());
    }
    let others = LINK_TYPES.iter().filter_map(|kind| {
        let url = links.get(kind)?;
        Some(((*kind).to_owned(), url.as_str().into()))
    });
    let others: Object = others.collect();
    if !others.is_empty() {
        result.insert("links".into(), others.into());
    }
    Ok(result)
}

fn check_keywords(keywords: &Element) -> Result<()> {
    let mut seen = HashSet::new();
    for keyword in keywords.all("keyword") {
        if let Some(value) = localized(std::iter::once(keyword), "keyword", 100)?
            && !seen.insert(util::down(&value))
        {
            return Err(repeated("keyword", &value));
        }
    }
    if seen.len() > 50 {
        return Err(more_than(50, "keyword"));
    }
    Ok(())
}

// AppHub matches descriptions in the raw text, release notes included:
// <description([^>]*)>([\s\S]*?)</description>
fn check_descriptions(xml: &str) -> Result<()> {
    let mut have_default = false;
    let mut locales = HashSet::new();
    let mut rest = xml;
    while let Some((_, after)) = rest.split_once("<description")
        && let Some((attributes, after)) = after.split_once('>')
        && let Some((body, after)) = after.split_once("</description>")
    {
        rest = after;
        if !attributes.contains("xml:lang=") {
            if !have_default {
                if body.is_empty() {
                    return Err(missing("description"));
                }
                check_description(body)?;
                have_default = true;
            }
        } else if let Some(lang) = xml_lang(attributes)
            && !body.is_empty()
        {
            if !locales.insert(locale_key(lang)?) {
                return Err(repeated("description", lang));
            }
            check_description(body)?;
        }
    }
    if have_default {
        Ok(())
    } else {
        Err(missing("description"))
    }
}

// xml:lang=["']([^"']+)["']
fn xml_lang(attributes: &str) -> Option<&str> {
    const QUOTES: [char; 2] = ['"', '\''];
    attributes.split("xml:lang=").skip(1).find_map(|rest| {
        let (lang, _) = rest.strip_prefix(QUOTES)?.split_once(QUOTES)?;
        (!lang.is_empty()).then_some(lang)
    })
}

fn check_description(body: &str) -> Result<()> {
    let empty = || {
        invalid(gettext(
            "The MetaInfo description has an empty paragraph or list.",
        ))
    };
    let root = parse(&format!("<description>{body}</description>"))?;
    let mut blocks = 0;
    for block in root
        .first("description")
        .map(|root| root.children.as_slice())
        .unwrap_or_default()
    {
        let block = match block {
            Node::Text(text) if blank(text) => continue,
            Node::Text(_) => {
                return fail(gettext(
                    "The MetaInfo description has text outside p, ul and ol.",
                ));
            }
            Node::Element(block) => block,
        };
        match block.name.as_str() {
            "p" => {
                check_inline(block)?;
                if !block.has_text() {
                    return Err(empty());
                }
            }
            "ul" | "ol" => {
                // Children other than li are skipped, as in AppHub.
                let items: Vec<_> = block.all("li").collect();
                if items.is_empty() {
                    return Err(empty());
                }
                if items.len() > 100 {
                    return Err(more_than(100, "li in one list"));
                }
                for item in items {
                    check_inline(item)?;
                    if !item.has_text() {
                        return Err(empty());
                    }
                }
            }
            name => return Err(unexpected_markup(name)),
        }
        blocks += 1;
    }
    if blocks == 0 {
        return Err(missing("description"));
    }
    // Old MetaInfo translates inside one description with <p xml:lang>, which counts here.
    if blocks > 100 {
        return Err(more_than(100, "p, ul and ol in the description"));
    }
    Ok(())
}

fn unexpected_markup(name: &str) -> Error {
    invalid(i18n_f(
        "The MetaInfo description may use only p, ul, ol, li, em and code, not %s.",
        &[name],
    ))
}

fn check_inline(node: &Element) -> Result<()> {
    for child in node.elements() {
        if child.name != "em" && child.name != "code" {
            return Err(unexpected_markup(&child.name));
        }
        if let Some(inner) = child.elements().next() {
            return Err(unexpected_markup(&inner.name));
        }
    }
    Ok(())
}

// A loose SPDX grammar (AND binds tighter than OR). AppHub also checks ids against the SPDX list,
// which is not ported, so any id passes unless `metadata` asks for AppHub's own set.
fn spdx_ok(expression: &str, metadata: bool) -> bool {
    let spaced = expression.replace('(', " ( ").replace(')', " ) ");
    let mut parser = Spdx {
        tokens: spaced.split_ascii_whitespace().collect(),
        metadata,
    };
    parser.tokens.reverse();
    parser.any_of() == Some(true) && parser.tokens.is_empty()
}

struct Spdx<'a> {
    /// Next token last.
    tokens: Vec<&'a str>,
    metadata: bool,
}

// None is a syntax error, else whether the license suits.
impl Spdx<'_> {
    fn eat(&mut self, word: &str) -> bool {
        let found = self
            .tokens
            .last()
            .is_some_and(|token| token.eq_ignore_ascii_case(word));
        if found {
            self.tokens.pop();
        }
        found
    }

    fn any_of(&mut self) -> Option<bool> {
        let mut result = self.all_of()?;
        while self.eat("OR") {
            result |= self.all_of()?;
        }
        Some(result)
    }

    fn all_of(&mut self) -> Option<bool> {
        let mut result = self.atom()?;
        while self.eat("AND") {
            result &= self.atom()?;
        }
        Some(result)
    }

    fn id(&mut self) -> Option<&str> {
        let is_id = |token: &&str| {
            token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b':' | b'+' | b'-'))
                && !["AND", "OR", "WITH"]
                    .iter()
                    .any(|word| token.eq_ignore_ascii_case(word))
        };
        self.tokens.pop().filter(is_id)
    }

    fn atom(&mut self) -> Option<bool> {
        if self.eat("(") {
            let inner = self.any_of()?;
            return self.eat(")").then_some(inner);
        }
        let metadata = self.metadata;
        let id = self.id()?;
        // GFDL-1.3+ parses as GFDL-1.3 with a plus.
        let suits = METADATA_LICENSES.contains(&id.strip_suffix('+').unwrap_or(id));
        let exception = self.eat("WITH");
        if exception {
            self.id()?;
        }
        Some(!metadata || (suits && !exception))
    }
}
