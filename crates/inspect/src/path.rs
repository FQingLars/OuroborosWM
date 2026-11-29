//! Stable object identity across tree rebuilds.
//!
//! `ObjectId` is a runtime handle: it is cheap, but it changes when the workspace
//! is rebuilt from a hot-reloaded config. Long-lived consumers (inspector
//! sessions, IPC clients, persisted overrides) need an identity that survives
//! that rebuild, so they address objects by a path of `(type, name, index)`
//! segments from the root.

use serde::{Deserialize, Serialize};

/// One level of an [`ObjectPath`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PathSegment {
    /// Registered type name (`root`, `window`, `panel`, `text`, ...).
    pub type_name: String,
    /// Explicit user name, if the object has one.
    pub name: String,
    /// Index among same-type siblings. Only used when `name` is empty.
    pub index: usize,
}

impl PathSegment {
    #[must_use]
    pub fn new(type_name: impl Into<String>, name: impl Into<String>, index: usize) -> Self {
        Self {
            type_name: type_name.into(),
            name: name.into(),
            index,
        }
    }

    fn encoded(&self) -> String {
        let type_name = escape(&self.type_name);
        if self.name.is_empty() {
            format!("{type_name}#{}", self.index)
        } else {
            format!("{type_name}:{}", escape(&self.name))
        }
    }
}

/// Path from the workspace root to an object, excluding the root itself.
///
/// The canonical [`ObjectPath::key`] is stable across hot reloads as long as
/// names and sibling order are stable. A single named top-level object keeps its
/// historical name (`panel`, `window:kitty`, ...) so existing `user.json`
/// sidecars keep working.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ObjectPath {
    segments: Vec<PathSegment>,
}

impl ObjectPath {
    #[must_use]
    pub fn new(segments: Vec<PathSegment>) -> Self {
        Self { segments }
    }

    #[must_use]
    pub fn segments(&self) -> &[PathSegment] {
        &self.segments
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Canonical key used by overrides and IPC.
    #[must_use]
    pub fn key(&self) -> String {
        if let [segment] = self.segments.as_slice() {
            return if segment.name.is_empty() {
                segment.encoded()
            } else {
                segment.name.clone()
            };
        }
        self.segments
            .iter()
            .enumerate()
            .map(|(index, segment)| {
                if index == 0 && !segment.name.is_empty() {
                    escape(&segment.name)
                } else {
                    segment.encoded()
                }
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    /// Parses a canonical key produced by [`ObjectPath::key`].
    ///
    /// A legacy top-level name such as `panel` has no type in the key and is
    /// represented as a name-only segment; resolution then matches it by name.
    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        if key.is_empty() {
            return Some(Self::default());
        }
        let mut segments = Vec::new();
        for raw in key.split('/') {
            if raw.is_empty() {
                return None;
            }
            if let Some(position) = raw.find([':', '#']) {
                let separator = raw.as_bytes()[position] as char;
                let type_name = unescape(&raw[..position]);
                let tail = &raw[position + 1..];
                if type_name.is_empty() || tail.is_empty() {
                    return None;
                }
                if separator == '#' {
                    segments.push(PathSegment::new(type_name, "", tail.parse().ok()?));
                } else {
                    segments.push(PathSegment::new(type_name, unescape(tail), 0));
                }
            } else {
                let name = unescape(raw);
                if name.is_empty() {
                    return None;
                }
                segments.push(PathSegment::new("", name, 0));
            }
        }
        Some(Self::new(segments))
    }

    /// Last named segment, used as a compatibility fallback for old overrides.
    #[must_use]
    pub fn legacy_name(&self) -> Option<&str> {
        self.segments
            .iter()
            .rev()
            .find(|segment| !segment.name.is_empty())
            .map(|segment| segment.name.as_str())
    }
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '%' => out.push_str("%25"),
            '/' => out.push_str("%2F"),
            ':' => out.push_str("%3A"),
            '#' => out.push_str("%23"),
            other => out.push(other),
        }
    }
    out
}

fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character != '%' {
            out.push(character);
            continue;
        }
        let high = characters.next();
        let low = characters.next();
        let decoded = match (high, low) {
            (Some(high), Some(low)) => u8::from_str_radix(&format!("{high}{low}"), 16)
                .ok()
                .and_then(|byte| char::from_u32(u32::from(byte))),
            _ => None,
        };
        match decoded {
            Some('%') => out.push('%'),
            Some('/') => out.push('/'),
            Some(':') => out.push(':'),
            Some('#') => out.push('#'),
            _ => {
                out.push('%');
                if let Some(high) = high {
                    out.push(high);
                }
                if let Some(low) = low {
                    out.push(low);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{ObjectPath, PathSegment};

    #[test]
    fn a_single_named_object_keeps_its_legacy_name() {
        let path = ObjectPath::new(vec![PathSegment::new("panel", "panel", 0)]);
        assert_eq!(path.key(), "panel");
        assert_eq!(path.legacy_name(), Some("panel"));
    }

    #[test]
    fn nested_names_form_a_slash_separated_path() {
        let path = ObjectPath::new(vec![
            PathSegment::new("panel", "panel", 0),
            PathSegment::new("button", "menu", 0),
        ]);
        assert_eq!(path.key(), "panel/button:menu");
    }

    #[test]
    fn unnamed_objects_use_a_type_index_segment() {
        let path = ObjectPath::new(vec![
            PathSegment::new("panel", "panel", 0),
            PathSegment::new("text", "", 2),
        ]);
        assert_eq!(path.key(), "panel/text#2");
    }

    #[test]
    fn separators_in_names_are_escaped() {
        let path = ObjectPath::new(vec![
            PathSegment::new("window", "window:a/b", 0),
            PathSegment::new("text", "", 1),
        ]);
        assert_eq!(path.key(), "window%3Aa%2Fb/text#1");
    }

    #[test]
    fn the_last_named_segment_is_the_legacy_fallback() {
        let path = ObjectPath::new(vec![
            PathSegment::new("panel", "panel", 0),
            PathSegment::new("button", "menu", 0),
            PathSegment::new("text", "", 0),
        ]);
        assert_eq!(path.legacy_name(), Some("menu"));
    }

    #[test]
    fn parse_reads_named_and_indexed_segments() {
        let path = ObjectPath::parse("panel/button:menu/text#2").unwrap();
        assert_eq!(
            path.segments(),
            &[
                PathSegment::new("", "panel", 0),
                PathSegment::new("button", "menu", 0),
                PathSegment::new("text", "", 2),
            ]
        );
    }

    #[test]
    fn parse_unescapes_separators_in_names() {
        let path = ObjectPath::parse("window%3Aa%2Fb/text#1").unwrap();
        assert_eq!(path.segments()[0].name, "window:a/b");
        assert_eq!(path.key(), "window%3Aa%2Fb/text#1");
    }

    #[test]
    fn parse_rejects_empty_or_malformed_keys() {
        assert!(ObjectPath::parse("").unwrap().is_empty());
        assert!(ObjectPath::parse("a//b").is_none());
        assert!(ObjectPath::parse("text#x").is_none());
        assert!(ObjectPath::parse(":name").is_none());
        assert!(ObjectPath::parse("#0").is_none());
    }
}
