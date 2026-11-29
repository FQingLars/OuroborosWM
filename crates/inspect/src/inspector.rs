use std::collections::{BTreeMap, HashMap};
use std::fmt;

use ouroboroswm_core::ObjectId;
use serde_json::Value;

use crate::{
    AttributeDef, AttributeKind, Change, InspectError, ObjectType, SubscriptionId, TypeId,
    TypeRegistry,
};

type Subscriber = Box<dyn FnMut(&Change)>;

#[derive(Debug)]
struct Binding {
    type_id: TypeId,
    /// User-edited values (the `User` style layer). This is the only map that
    /// is persisted by autosave.
    source: BTreeMap<String, Value>,
    /// Values computed by the style engine. Never serialized or notified.
    computed: Option<BTreeMap<String, Value>>,
}

/// Per-object attribute values and change subscriptions.
///
/// An object must be bound to a registered type before any attribute can be
/// read or written. Binding is a pure bookkeeping operation: it does not emit
/// [`Change`] events, and rebinding discards the previous type's source and
/// computed values.
pub struct Inspector {
    registry: TypeRegistry,
    bindings: HashMap<ObjectId, Binding>,
    subscribers: HashMap<SubscriptionId, Subscriber>,
    next_subscription: u64,
}

impl fmt::Debug for Inspector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inspector")
            .field("registry", &self.registry)
            .field("bindings", &self.bindings)
            .field("subscribers", &self.subscribers.len())
            .finish_non_exhaustive()
    }
}

impl Default for Inspector {
    fn default() -> Self {
        Self {
            registry: TypeRegistry::new(),
            bindings: HashMap::new(),
            subscribers: HashMap::new(),
            next_subscription: 0,
        }
    }
}

impl Inspector {
    /// Creates an inspector with an empty type registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an inspector using an existing registry.
    #[must_use]
    pub fn with_registry(registry: TypeRegistry) -> Self {
        Self {
            registry,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn registry(&self) -> &TypeRegistry {
        &self.registry
    }

    /// Registers a type in the inspector's registry.
    pub fn register_type(&mut self, ty: ObjectType) -> Result<TypeId, InspectError> {
        self.registry.register(ty)
    }

    /// Returns the schema of a registered type.
    pub fn schema(&self, type_id: TypeId) -> Result<&[AttributeDef], InspectError> {
        self.registry.schema(type_id)
    }

    /// Binds an object to a registered type, replacing any previous binding.
    pub fn bind(&mut self, object: ObjectId, type_id: TypeId) -> Result<(), InspectError> {
        self.registry.get(type_id)?;
        self.bindings.insert(
            object,
            Binding {
                type_id,
                source: BTreeMap::new(),
                computed: None,
            },
        );
        Ok(())
    }

    /// Removes the binding and all source/computed values of `object`.
    pub fn unbind(&mut self, object: ObjectId) -> Result<(), InspectError> {
        self.bindings
            .remove(&object)
            .ok_or(InspectError::UnboundObject(object))?;
        Ok(())
    }

    #[must_use]
    pub fn is_bound(&self, object: ObjectId) -> bool {
        self.bindings.contains_key(&object)
    }

    /// Returns the type an object is bound to.
    pub fn bound_type(&self, object: ObjectId) -> Result<TypeId, InspectError> {
        self.bindings
            .get(&object)
            .map(|binding| binding.type_id)
            .ok_or(InspectError::UnboundObject(object))
    }

    /// Sets an attribute's source value, validating it against its kind.
    ///
    /// Writing the value that is already effective (including writing a default
    /// over an absent override) is a no-op and does not notify subscribers.
    pub fn set(
        &mut self,
        object: ObjectId,
        attribute: &str,
        value: Value,
    ) -> Result<(), InspectError> {
        let change = {
            let binding = self
                .bindings
                .get_mut(&object)
                .ok_or(InspectError::UnboundObject(object))?;
            let def = definition(&self.registry, binding.type_id, attribute)?;
            if def.read_only {
                return Err(InspectError::ReadOnlyAttribute(attribute.to_owned()));
            }
            let value = normalize(def, value)?;
            let old = binding
                .source
                .get(attribute)
                .cloned()
                .unwrap_or_else(|| def.default.clone());
            if old == value {
                return Ok(());
            }
            binding.source.insert(attribute.to_owned(), value.clone());
            Change {
                object,
                attribute: attribute.to_owned(),
                old: Some(old),
                new: Some(value),
            }
        };
        self.notify(&change);
        Ok(())
    }

    /// Returns the effective source value: the override if present, else the
    /// attribute's default.
    pub fn get(&self, object: ObjectId, attribute: &str) -> Result<Value, InspectError> {
        let binding = self
            .bindings
            .get(&object)
            .ok_or(InspectError::UnboundObject(object))?;
        let def = definition(&self.registry, binding.type_id, attribute)?;
        Ok(binding
            .source
            .get(attribute)
            .cloned()
            .unwrap_or_else(|| def.default.clone()))
    }

    /// Returns only the persisted (source) overrides of an object.
    ///
    /// This map is the input to autosave: computed values never appear here.
    pub fn source(&self, object: ObjectId) -> Result<&BTreeMap<String, Value>, InspectError> {
        let binding = self
            .bindings
            .get(&object)
            .ok_or(InspectError::UnboundObject(object))?;
        Ok(&binding.source)
    }

    /// Removes a source override, restoring the attribute's default.
    ///
    /// Notifies only when an override was actually present; `new` is the
    /// default value, because that is the value visible through `get` afterwards.
    pub fn reset(&mut self, object: ObjectId, attribute: &str) -> Result<(), InspectError> {
        let change = {
            let binding = self
                .bindings
                .get_mut(&object)
                .ok_or(InspectError::UnboundObject(object))?;
            let def = definition(&self.registry, binding.type_id, attribute)?;
            if def.read_only {
                return Err(InspectError::ReadOnlyAttribute(attribute.to_owned()));
            }
            let Some(old) = binding.source.remove(attribute) else {
                return Ok(());
            };
            Change {
                object,
                attribute: attribute.to_owned(),
                old: Some(old),
                new: Some(def.default.clone()),
            }
        };
        self.notify(&change);
        Ok(())
    }

    /// Sets a value computed by the style engine.
    ///
    /// The value is validated against the schema but is stored separately from
    /// source values and does not trigger subscriptions: it is not a user edit.
    pub fn set_computed(
        &mut self,
        object: ObjectId,
        attribute: &str,
        value: Value,
    ) -> Result<(), InspectError> {
        let binding = self
            .bindings
            .get_mut(&object)
            .ok_or(InspectError::UnboundObject(object))?;
        let def = definition(&self.registry, binding.type_id, attribute)?;
        if def.read_only {
            return Err(InspectError::ReadOnlyAttribute(attribute.to_owned()));
        }
        let value = normalize(def, value)?;
        binding
            .computed
            .get_or_insert_with(BTreeMap::new)
            .insert(attribute.to_owned(), value);
        Ok(())
    }

    /// Removes every computed value of `object`, leaving source values intact.
    ///
    /// Style recomputation calls this before writing a fresh computed map so
    /// stale properties from a previous cascade do not linger.
    pub fn clear_computed(&mut self, object: ObjectId) -> Result<(), InspectError> {
        self.bindings
            .get_mut(&object)
            .ok_or(InspectError::UnboundObject(object))?
            .computed = None;
        Ok(())
    }

    /// Returns the raw computed map, if the style engine has produced one.
    pub fn computed(&self, object: ObjectId) -> Option<&BTreeMap<String, Value>> {
        self.bindings.get(&object)?.computed.as_ref()
    }

    /// Returns the effective computed value: computed override, then source
    /// override, then the attribute's default.
    pub fn get_computed(&self, object: ObjectId, attribute: &str) -> Result<Value, InspectError> {
        let binding = self
            .bindings
            .get(&object)
            .ok_or(InspectError::UnboundObject(object))?;
        let def = definition(&self.registry, binding.type_id, attribute)?;
        let value = binding
            .computed
            .as_ref()
            .and_then(|values| values.get(attribute))
            .or_else(|| binding.source.get(attribute))
            .cloned()
            .unwrap_or_else(|| def.default.clone());
        Ok(value)
    }

    /// Subscribes to source changes. Returns a stable id used to unsubscribe.
    pub fn subscribe(&mut self, callback: Subscriber) -> SubscriptionId {
        let id = SubscriptionId::new(self.next_subscription);
        self.next_subscription += 1;
        self.subscribers.insert(id, callback);
        id
    }

    /// Removes a subscription. Returns `true` if the id was active.
    pub fn unsubscribe(&mut self, id: SubscriptionId) -> bool {
        self.subscribers.remove(&id).is_some()
    }

    /// Calls subscribers with no source/computed map borrowed, so callbacks can
    /// observe a fully committed mutation. Callbacks must not re-enter the
    /// inspector itself.
    fn notify(&mut self, change: &Change) {
        for callback in self.subscribers.values_mut() {
            callback(change);
        }
    }
}

fn definition<'a>(
    registry: &'a TypeRegistry,
    type_id: TypeId,
    attribute: &str,
) -> Result<&'a AttributeDef, InspectError> {
    registry
        .schema(type_id)?
        .iter()
        .find(|def| def.name == attribute)
        .ok_or_else(|| InspectError::UnknownAttribute(attribute.to_owned()))
}

fn normalize(def: &AttributeDef, value: Value) -> Result<Value, InspectError> {
    def.validate(&value)?;
    if def.kind == AttributeKind::Float
        && let Some(float) = value.as_number().and_then(serde_json::Number::as_f64)
    {
        return Ok(Value::from(float));
    }
    Ok(value)
}
