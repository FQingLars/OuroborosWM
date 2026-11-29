use ouroboroswm_inspect::{AttributeDef, AttributeKind, InspectError, ObjectType, TypeRegistry};
use serde_json::json;

fn window() -> ObjectType {
    ObjectType::new(
        "window",
        vec![
            AttributeDef::new("title", AttributeKind::String, json!("untitled")),
            AttributeDef::new("visible", AttributeKind::Bool, json!(true)),
        ],
    )
}

#[test]
fn duplicate_type_name_is_rejected() {
    let mut registry = TypeRegistry::new();
    let first = registry.register(window()).unwrap();
    let err = registry.register(window()).unwrap_err();

    assert!(matches!(err, InspectError::DuplicateType(name) if name == "window"));
    // The failed registration must not hand out a second id.
    assert_eq!(registry.id_by_name("window").unwrap(), first);
    assert_eq!(registry.schema(first).unwrap().len(), 2);
}

#[test]
fn lookup_by_id_and_name() {
    let mut registry = TypeRegistry::new();
    let id = registry.register(window()).unwrap();

    assert_eq!(registry.get(id).unwrap().name(), "window");
    let (by_name, ty) = registry.get_by_name("window").unwrap();
    assert_eq!(by_name, id);
    assert_eq!(ty.name(), "window");
    assert_eq!(registry.name(id).unwrap(), "window");
    assert_eq!(registry.id_by_name("window").unwrap(), id);
}

#[test]
fn ids_are_stable_and_distinct() {
    let mut registry = TypeRegistry::new();
    let window_id = registry.register(window()).unwrap();
    let button_id = registry
        .register(ObjectType::new("button", vec![]))
        .unwrap();

    assert_ne!(window_id, button_id);
    assert_eq!(registry.get(window_id).unwrap().name(), "window");
    assert_eq!(registry.get(button_id).unwrap().name(), "button");
}

#[test]
fn schema_lookup() {
    let mut registry = TypeRegistry::new();
    let id = registry.register(window()).unwrap();

    let schema = registry.schema(id).unwrap();
    assert_eq!(schema.len(), 2);
    assert_eq!(schema[0].name, "title");
    assert_eq!(schema[0].kind, AttributeKind::String);
    assert_eq!(registry.schema_by_name("window").unwrap().len(), 2);
}

#[test]
fn unknown_type_errors() {
    let mut registry = TypeRegistry::new();
    let missing = registry.id_by_name("button");
    assert!(matches!(missing, Err(InspectError::UnknownTypeName(name)) if name == "button"));

    let id = registry.register(window()).unwrap();
    // A second registry must not resolve ids issued by the first one.
    let other = TypeRegistry::new();
    assert!(matches!(
        other.schema(id),
        Err(InspectError::UnknownType(_))
    ));
    assert!(matches!(other.get(id), Err(InspectError::UnknownType(_))));
    assert!(matches!(
        registry.get_by_name("button"),
        Err(InspectError::UnknownTypeName(_))
    ));
}

#[test]
fn attribute_def_builders() {
    let def = AttributeDef::new("x", AttributeKind::Int, json!(0))
        .read_only()
        .inheritable()
        .description("an x coordinate");

    assert!(def.read_only);
    assert!(def.inheritable);
    assert_eq!(def.description, "an x coordinate");
    assert_eq!(def.default, json!(0));
}
