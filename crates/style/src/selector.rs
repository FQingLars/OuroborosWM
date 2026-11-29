//! Minimal CSS-subset selectors and their matching semantics.
//!
//! Supported: type names, `.class`, `#<numeric-id>`, `:state`, `*`, descendant
//! (whitespace) and child (`>`) combinators. There is no CSS text parser for
//! rule bodies, no `@media`, no `!important` and no sibling combinators.

use std::fmt;

use crate::{StyleError, StyleTarget};

/// Relationship between two consecutive compound selectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Combinator {
    /// Whitespace: any ancestor matches.
    Descendant,
    /// `>`: only the immediate parent matches.
    Child,
}

/// CSS-like specificity, compared lexicographically in declaration order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Specificity {
    /// Number of `#id` selectors.
    pub ids: u32,
    /// Number of `.class` and `:state` selectors.
    pub classes_and_states: u32,
    /// Number of type-name selectors.
    pub types: u32,
}

/// A single compound selector: several simple selectors with no combinator.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Compound {
    universal: bool,
    type_name: Option<String>,
    id: Option<u64>,
    classes: Vec<String>,
    states: Vec<String>,
}

impl Compound {
    fn matches(&self, target: &StyleTarget) -> bool {
        if self.id.is_some_and(|id| target.id != id) {
            return false;
        }
        if self
            .type_name
            .as_ref()
            .is_some_and(|name| name != &target.type_name)
        {
            return false;
        }
        self.classes
            .iter()
            .all(|class| target.classes.iter().any(|other| other == class))
            && self
                .states
                .iter()
                .all(|state| target.states.iter().any(|other| other == state))
    }
}

impl fmt::Display for Compound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.universal {
            write!(f, "*")?;
        }
        if let Some(name) = &self.type_name {
            write!(f, "{name}")?;
        }
        if let Some(id) = self.id {
            write!(f, "#{id}")?;
        }
        for class in &self.classes {
            write!(f, ".{class}")?;
        }
        for state in &self.states {
            write!(f, ":{state}")?;
        }
        Ok(())
    }
}

/// A parsed selector, left to right, with its combinators.
///
/// Construct one with [`Selector::parse`], then use [`Selector::matches`] and
/// [`Selector::specificity`] in the cascade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selector {
    compounds: Vec<Compound>,
    combinators: Vec<Combinator>,
}

impl Selector {
    /// Parses a selector from the supported subset.
    ///
    /// Returns [`StyleError::InvalidSelector`] for anything outside the subset
    /// (sibling combinators, attribute selectors, pseudo-functions, empty
    /// compounds, trailing combinators, non-numeric ids, unsupported chars).
    pub fn parse(input: &str) -> Result<Self, StyleError> {
        let invalid = |reason: &str| StyleError::InvalidSelector {
            input: input.to_owned(),
            reason: reason.to_owned(),
        };
        let chars: Vec<char> = input.chars().collect();
        let mut index = 0;
        let mut compounds = Vec::new();
        let mut combinators = Vec::new();
        let mut current = Compound::default();
        let mut pending: Option<Combinator> = None;
        let mut has_compound = false;

        while index < chars.len() {
            let ch = chars[index];
            if ch.is_whitespace() {
                if has_compound && pending.is_none() {
                    pending = Some(Combinator::Descendant);
                }
                index += 1;
                continue;
            }

            match ch {
                '>' => {
                    if pending == Some(Combinator::Child) {
                        return Err(invalid("unexpected `>`"));
                    }
                    if !has_compound {
                        return Err(invalid("`>` must follow a compound selector"));
                    }
                    pending = Some(Combinator::Child);
                    index += 1;
                }
                '*' => {
                    start_simple(
                        &mut compounds,
                        &mut combinators,
                        &mut current,
                        &mut pending,
                        &mut has_compound,
                    );
                    current.universal = true;
                    index += 1;
                }
                '.' | ':' => {
                    index += 1;
                    let Some((name, next)) = parse_ident(&chars, index) else {
                        return Err(invalid("expected a name after `.` or `:`"));
                    };
                    index = next;
                    start_simple(
                        &mut compounds,
                        &mut combinators,
                        &mut current,
                        &mut pending,
                        &mut has_compound,
                    );
                    if ch == '.' {
                        current.classes.push(name);
                    } else {
                        current.states.push(name);
                    }
                }
                '#' => {
                    index += 1;
                    let digits_start = index;
                    while index < chars.len() && chars[index].is_ascii_digit() {
                        index += 1;
                    }
                    if digits_start == index {
                        return Err(invalid("`#` must be followed by a numeric id"));
                    }
                    let digits: String = chars[digits_start..index].iter().collect();
                    let id = digits
                        .parse::<u64>()
                        .map_err(|_| invalid("id is out of range for u64"))?;
                    start_simple(
                        &mut compounds,
                        &mut combinators,
                        &mut current,
                        &mut pending,
                        &mut has_compound,
                    );
                    if current.id.replace(id).is_some() {
                        return Err(invalid("duplicate id selector"));
                    }
                }
                ch if is_ident_start(ch) => {
                    let (name, next) = parse_ident(&chars, index).expect("ident start checked");
                    index = next;
                    start_simple(
                        &mut compounds,
                        &mut combinators,
                        &mut current,
                        &mut pending,
                        &mut has_compound,
                    );
                    if current.type_name.replace(name).is_some() {
                        return Err(invalid("duplicate type selector"));
                    }
                }
                ch => {
                    return Err(invalid(&format!("unexpected character `{ch}`")));
                }
            }
        }

        if pending == Some(Combinator::Child) {
            return Err(invalid("selector ends with `>`"));
        }
        if !has_compound {
            return Err(invalid("empty selector"));
        }
        compounds.push(current);

        Ok(Self {
            compounds,
            combinators,
        })
    }

    /// Whether this selector matches `target`, including its ancestor chain.
    pub fn matches(&self, target: &StyleTarget) -> bool {
        if self.compounds.is_empty() {
            return false;
        }
        self.matches_at(target, self.compounds.len() - 1)
    }

    /// Specificity of the whole selector.
    pub fn specificity(&self) -> Specificity {
        self.compounds
            .iter()
            .fold(Specificity::default(), |mut acc, compound| {
                acc.ids += u32::from(compound.id.is_some());
                acc.classes_and_states += compound.classes.len() as u32;
                acc.classes_and_states += compound.states.len() as u32;
                acc.types += u32::from(compound.type_name.is_some());
                acc
            })
    }

    fn matches_at(&self, node: &StyleTarget, index: usize) -> bool {
        if !self.compounds[index].matches(node) {
            return false;
        }
        if index == 0 {
            return true;
        }

        match self.combinators[index - 1] {
            Combinator::Child => node
                .parent
                .as_deref()
                .is_some_and(|parent| self.matches_at(parent, index - 1)),
            Combinator::Descendant => {
                let mut ancestor = node.parent.as_deref();
                while let Some(parent) = ancestor {
                    if self.matches_at(parent, index - 1) {
                        return true;
                    }
                    ancestor = parent.parent.as_deref();
                }
                false
            }
        }
    }
}

impl fmt::Display for Selector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, compound) in self.compounds.iter().enumerate() {
            if index > 0 {
                match self.combinators[index - 1] {
                    Combinator::Descendant => write!(f, " ")?,
                    Combinator::Child => write!(f, " > ")?,
                }
            }
            write!(f, "{compound}")?;
        }
        Ok(())
    }
}

/// Starts a new compound when a combinator is pending.
fn start_simple(
    compounds: &mut Vec<Compound>,
    combinators: &mut Vec<Combinator>,
    current: &mut Compound,
    pending: &mut Option<Combinator>,
    has_compound: &mut bool,
) {
    if let Some(combinator) = pending.take() {
        compounds.push(std::mem::take(current));
        combinators.push(combinator);
    }
    *has_compound = true;
}

fn parse_ident(chars: &[char], mut index: usize) -> Option<(String, usize)> {
    if index >= chars.len() || !is_ident_start(chars[index]) {
        return None;
    }
    let start = index;
    index += 1;
    while index < chars.len() && is_ident_continue(chars[index]) {
        index += 1;
    }
    Some((chars[start..index].iter().collect(), index))
}

fn is_ident_start(ch: char) -> bool {
    ch.is_ascii_alphabetic() || ch == '_'
}

fn is_ident_continue(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'
}

#[cfg(test)]
mod tests {
    use super::Selector;

    #[test]
    fn display_round_trips_the_supported_syntax() {
        for input in [
            "*",
            "panel",
            "#42",
            "panel.box.large:active",
            "panel > text",
            "panel:active .box > #7",
        ] {
            assert_eq!(Selector::parse(input).unwrap().to_string(), input);
        }
    }

    #[test]
    fn trailing_whitespace_is_allowed_but_trailing_child_combinator_is_not() {
        assert!(Selector::parse("panel  ").is_ok());
        assert!(Selector::parse("panel  >  text").is_ok());
        assert!(Selector::parse("panel >").is_err());
        assert!(Selector::parse("panel >   ").is_err());
    }

    #[test]
    fn specificity_counts_each_simple_selector() {
        let specificity = Selector::parse("#1 panel.box:active")
            .unwrap()
            .specificity();
        assert_eq!(specificity.ids, 1);
        assert_eq!(specificity.classes_and_states, 2);
        assert_eq!(specificity.types, 1);
    }
}
