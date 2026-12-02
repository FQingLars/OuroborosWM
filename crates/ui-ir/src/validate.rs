//! Validation boundary for the declarative UI contract.
//!
//! Validation is intentionally a pure read-only pass. A failed candidate
//! produces no [`ValidatedChangeSet`], so callers cannot accidentally commit
//! half of it.

use std::collections::{BTreeMap, HashMap, HashSet};

use ouroboroswm_core::Rect;
use ouroboroswm_inspect::{AttributeDef, AttributeKind, TypeRegistry};

use crate::{
    Effect, EffectBatch, GeometryBatch, IrError, NodeSpec, StableKey, StyleSheetSpec, TreeSpec,
};

/// A candidate document produced by the declarative loader.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChangeSet {
    /// Declared tree.
    pub tree: TreeSpec,
    /// Declared style sheet.
    pub styles: StyleSheetSpec,
    /// State effects from the current behavior dispatch.
    pub effects: EffectBatch,
    /// Geometry proposals from layout/drag/restore.
    pub geometry: GeometryBatch,
}

/// A change set that passed every structural, schema and effect check.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedChangeSet(ChangeSet);

impl ValidatedChangeSet {
    #[must_use]
    pub fn as_inner(&self) -> &ChangeSet {
        &self.0
    }

    #[must_use]
    pub fn into_inner(self) -> ChangeSet {
        self.0
    }
}

/// Validates trees, styles, effects and geometry against a type registry.
#[derive(Debug)]
pub struct Validator {
    registry: TypeRegistry,
    properties: BTreeMap<String, AttributeKind>,
}

impl Validator {
    /// Builds a validator and checks that property names have a single kind
    /// across all registered types. Ambiguous schemas are a load error, not a
    /// runtime guess.
    pub fn new(registry: TypeRegistry) -> Result<Self, IrError> {
        let mut properties = BTreeMap::new();
        for ty in registry.iter() {
            for attribute in ty.attributes() {
                if let Some(existing) = properties.get(&attribute.name) {
                    if existing != &attribute.kind {
                        return Err(IrError::ConflictingPropertyKind(attribute.name.clone()));
                    }
                } else {
                    properties.insert(attribute.name.clone(), attribute.kind.clone());
                }
            }
        }
        Ok(Self {
            registry,
            properties,
        })
    }

    #[must_use]
    pub fn registry(&self) -> &TypeRegistry {
        &self.registry
    }

    /// Validates the declared tree: unique keys, existing parents, no cycles,
    /// known types and schema-valid attributes.
    pub fn validate_tree(&self, tree: &TreeSpec) -> Result<(), IrError> {
        let mut by_key: HashMap<&str, &NodeSpec> = HashMap::new();
        for node in tree.nodes() {
            if node.type_name.is_empty() {
                return Err(IrError::EmptyTypeName);
            }
            if by_key.insert(node.key.as_str(), node).is_some() {
                return Err(IrError::DuplicateKey(node.key.to_string()));
            }
        }

        for node in tree.nodes() {
            if let Some(parent) = &node.parent
                && !by_key.contains_key(parent.as_str())
            {
                return Err(IrError::UnknownParent {
                    key: node.key.to_string(),
                    parent: parent.to_string(),
                });
            }

            self.registry
                .get_by_name(&node.type_name)
                .map_err(|_| IrError::UnknownType(node.type_name.clone()))?;
            for (name, value) in &node.attributes {
                let definition = self.attribute(&node.type_name, name)?;
                definition
                    .kind
                    .validate(value)
                    .map_err(|reason| IrError::InvalidValue {
                        type_name: node.type_name.clone(),
                        attribute: name.clone(),
                        reason,
                    })?;
            }
            if let Some(rect) = node.rect {
                validate_rect(&node.key, rect)?;
            }

            let mut seen = HashSet::new();
            seen.insert(node.key.as_str());
            let mut cursor = node.parent.as_ref();
            while let Some(parent) = cursor {
                if !seen.insert(parent.as_str()) {
                    return Err(IrError::ParentCycle(node.key.to_string()));
                }
                cursor = by_key
                    .get(parent.as_str())
                    .and_then(|node| node.parent.as_ref());
            }
        }
        Ok(())
    }

    /// Validates style selectors and declarations against the global property
    /// set. Selectors are parsed by `StyleRuleSpec::new`; this pass catches
    /// unknown properties and invalid values.
    pub fn validate_styles(&self, sheet: &StyleSheetSpec) -> Result<(), IrError> {
        for rule in sheet.rules() {
            for (property, value) in &rule.declarations {
                let kind = self
                    .properties
                    .get(property)
                    .ok_or_else(|| IrError::UnknownProperty(property.clone()))?;
                kind.validate(value)
                    .map_err(|reason| IrError::InvalidPropertyValue {
                        property: property.clone(),
                        reason,
                    })?;
            }
        }
        Ok(())
    }

    /// Validates effects against the committed tree. A batch either validates
    /// completely or not at all.
    pub fn validate_effects(&self, tree: &TreeSpec, batch: &EffectBatch) -> Result<(), IrError> {
        for effect in batch.effects() {
            match effect {
                Effect::SetAttribute {
                    target,
                    property,
                    value,
                } => {
                    let node = self.target(tree, "set_attribute", target)?;
                    let definition = self.attribute(&node.type_name, property)?;
                    if definition.read_only {
                        return Err(IrError::ReadOnlyAttribute {
                            type_name: node.type_name.clone(),
                            attribute: property.clone(),
                        });
                    }
                    definition
                        .kind
                        .validate(value)
                        .map_err(|reason| IrError::InvalidValue {
                            type_name: node.type_name.clone(),
                            attribute: property.clone(),
                            reason,
                        })?;
                }
                Effect::SetVisible { target, .. }
                | Effect::Raise { target }
                | Effect::Close { target }
                | Effect::RequestFrame { target }
                | Effect::CapturePointer { target, .. } => {
                    let _ = self.target(tree, "state", target)?;
                }
                Effect::Focus {
                    target: Some(target),
                } => {
                    let _ = self.target(tree, "focus", target)?;
                }
                Effect::Focus { target: None } => {}
            }
        }
        Ok(())
    }

    /// Validates geometry proposals: known targets and finite, non-negative
    /// rectangles. Zero-sized rectangles are allowed; the layout policy owns
    /// whether they are meaningful.
    pub fn validate_geometry(&self, tree: &TreeSpec, batch: &GeometryBatch) -> Result<(), IrError> {
        for proposal in batch.proposals() {
            let _ = self.target(tree, "geometry", &proposal.target)?;
            validate_rect(&proposal.target, proposal.rect)?;
        }
        Ok(())
    }

    /// Validates all four layers and returns a token that can only be produced
    /// by a successful pass.
    pub fn validate_change_set(&self, change: ChangeSet) -> Result<ValidatedChangeSet, IrError> {
        self.validate_tree(&change.tree)?;
        self.validate_styles(&change.styles)?;
        self.validate_effects(&change.tree, &change.effects)?;
        self.validate_geometry(&change.tree, &change.geometry)?;
        Ok(ValidatedChangeSet(change))
    }

    fn attribute(&self, type_name: &str, attribute: &str) -> Result<&AttributeDef, IrError> {
        let (_, ty) = self
            .registry
            .get_by_name(type_name)
            .map_err(|_| IrError::UnknownType(type_name.to_owned()))?;
        ty.attributes()
            .iter()
            .find(|definition| definition.name == attribute)
            .ok_or_else(|| IrError::UnknownAttribute {
                type_name: type_name.to_owned(),
                attribute: attribute.to_owned(),
            })
    }

    fn target<'a>(
        &self,
        tree: &'a TreeSpec,
        effect: &str,
        key: &StableKey,
    ) -> Result<&'a NodeSpec, IrError> {
        tree.get(key).ok_or_else(|| IrError::UnknownTarget {
            effect: effect.to_owned(),
            key: key.to_string(),
        })
    }
}

fn validate_rect(key: &StableKey, rect: Rect) -> Result<(), IrError> {
    if !rect.is_finite() || rect.width < 0.0 || rect.height < 0.0 {
        return Err(IrError::InvalidGeometry {
            key: key.to_string(),
            reason: format!("rectangle must be finite and non-negative: {rect:?}"),
        });
    }
    Ok(())
}
