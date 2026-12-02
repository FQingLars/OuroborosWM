use std::collections::HashMap;

use crate::id::next_type_id;
use crate::{AttributeDef, InspectError, ObjectType, TypeId};

/// Registry of known object types.
///
/// Registration assigns a stable, non-reused [`TypeId`]. Names are unique: a
/// second registration with an existing name fails without changing the
/// registry. Types are never removed, so ids stay valid for the registry's
/// lifetime.
#[derive(Clone, Debug, Default)]
pub struct TypeRegistry {
    types: HashMap<TypeId, ObjectType>,
    by_name: HashMap<String, TypeId>,
}

impl TypeRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a type and returns its stable id.
    pub fn register(&mut self, ty: ObjectType) -> Result<TypeId, InspectError> {
        if self.by_name.contains_key(&ty.name) {
            return Err(InspectError::DuplicateType(ty.name));
        }
        let id = next_type_id();
        self.by_name.insert(ty.name.clone(), id);
        self.types.insert(id, ty);
        Ok(id)
    }

    /// Looks up a type by the id returned from [`Self::register`].
    pub fn get(&self, id: TypeId) -> Result<&ObjectType, InspectError> {
        self.types.get(&id).ok_or(InspectError::UnknownType(id))
    }

    /// Looks up a type by name, returning both its id and its definition.
    pub fn get_by_name(&self, name: &str) -> Result<(TypeId, &ObjectType), InspectError> {
        let id = self.id_by_name(name)?;
        Ok((id, self.get(id)?))
    }

    /// Resolves a type name to its id.
    pub fn id_by_name(&self, name: &str) -> Result<TypeId, InspectError> {
        self.by_name
            .get(name)
            .copied()
            .ok_or_else(|| InspectError::UnknownTypeName(name.to_owned()))
    }

    /// Returns the registered name of a type id.
    pub fn name(&self, id: TypeId) -> Result<&str, InspectError> {
        Ok(self.get(id)?.name())
    }

    /// Returns the attribute schema of a type.
    pub fn schema(&self, id: TypeId) -> Result<&[AttributeDef], InspectError> {
        Ok(self.get(id)?.attributes())
    }

    /// Returns the attribute schema of a named type.
    pub fn schema_by_name(&self, name: &str) -> Result<&[AttributeDef], InspectError> {
        Ok(self.get_by_name(name)?.1.attributes())
    }

    /// Iterates over registered types in unspecified order.
    pub fn iter(&self) -> impl Iterator<Item = &ObjectType> {
        self.types.values()
    }

    /// Number of registered types.
    #[must_use]
    pub fn len(&self) -> usize {
        self.types.len()
    }

    /// Returns `true` when no types are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }
}
