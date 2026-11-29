use std::cell::RefCell;
use std::rc::Rc;

use ouroboroswm_core::ObjectId;
use ouroboroswm_inspect::{
    AttributeDef, AttributeKind, Change, InspectError, Inspector, ObjectType, TypeId,
};
use serde_json::{Value, json};

fn inspector() -> (Inspector, TypeId) {
    let mut inspector = Inspector::new();
    let type_id = inspector
        .register_type(ObjectType::new(
            "window",
            vec![
                AttributeDef::new("title", AttributeKind::String, json!("untitled")),
                AttributeDef::new("visible", AttributeKind::Bool, json!(true)),
                AttributeDef::new("z", AttributeKind::Int, json!(0)),
                AttributeDef::new("opacity", AttributeKind::Float, json!(1.0)),
                AttributeDef::new("tint", AttributeKind::Color, json!("#ffffff")),
                AttributeDef::new(
                    "mode",
                    AttributeKind::Enum(vec!["docked".into(), "floating".into()]),
                    json!("docked"),
                ),
                AttributeDef::new("tags", AttributeKind::List, json!([])),
                AttributeDef::new("meta", AttributeKind::Map, json!({})),
                AttributeDef::new("icon", AttributeKind::Asset, json!("icon.png")),
                AttributeDef::new("serial", AttributeKind::Int, json!(7)).read_only(),
            ],
        ))
        .unwrap();
    (inspector, type_id)
}

fn recorder(inspector: &mut Inspector) -> Rc<RefCell<Vec<Change>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&seen);
    inspector.subscribe(Box::new(move |change: &Change| {
        sink.borrow_mut().push(change.clone());
    }));
    seen
}

#[test]
fn bind_unknown_type_is_rejected() {
    let (mut inspector, _) = inspector();
    let mut other = Inspector::new();
    let foreign = other
        .register_type(ObjectType::new("other", vec![]))
        .unwrap();

    let err = inspector.bind(ObjectId::from_raw(1), foreign).unwrap_err();
    assert!(matches!(err, InspectError::UnknownType(_)));
    assert!(!inspector.is_bound(ObjectId::from_raw(1)));
    assert!(matches!(
        inspector.bind(ObjectId::from_raw(1), foreign),
        Err(InspectError::UnknownType(_))
    ));
}

#[test]
fn bind_rebind_and_unbind() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(1);

    inspector.bind(object, type_id).unwrap();
    assert!(inspector.is_bound(object));
    assert_eq!(inspector.bound_type(object).unwrap(), type_id);

    inspector.set(object, "title", json!("custom")).unwrap();
    // Rebinding keeps the object bound but discards the old type's values.
    inspector.bind(object, type_id).unwrap();
    assert!(inspector.source(object).unwrap().is_empty());
    assert_eq!(inspector.get(object, "title").unwrap(), json!("untitled"));
    assert!(inspector.computed(object).is_none());

    inspector.set(object, "title", json!("again")).unwrap();
    inspector.unbind(object).unwrap();
    assert!(!inspector.is_bound(object));
    assert!(inspector.computed(object).is_none());
    assert!(matches!(
        inspector.get(object, "title"),
        Err(InspectError::UnboundObject(_))
    ));
    assert!(matches!(
        inspector.unbind(object),
        Err(InspectError::UnboundObject(_))
    ));
}

#[test]
fn default_fallback_set_get_and_reset() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(2);
    inspector.bind(object, type_id).unwrap();

    assert_eq!(inspector.get(object, "title").unwrap(), json!("untitled"));
    assert!(inspector.source(object).unwrap().is_empty());

    inspector.set(object, "title", json!("hello")).unwrap();
    assert_eq!(inspector.get(object, "title").unwrap(), json!("hello"));
    assert_eq!(
        inspector.source(object).unwrap().get("title"),
        Some(&json!("hello"))
    );

    inspector.reset(object, "title").unwrap();
    assert_eq!(inspector.get(object, "title").unwrap(), json!("untitled"));
    assert!(inspector.source(object).unwrap().is_empty());
    // Reset on an attribute without an override is a no-op.
    inspector.reset(object, "title").unwrap();
    assert!(inspector.source(object).unwrap().is_empty());
}

#[test]
fn unknown_object_and_attribute_are_rejected() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(3);

    for result in [
        inspector.set(object, "title", json!("x")),
        inspector.get(object, "title").map(|_| ()),
        inspector.reset(object, "title"),
        inspector.set_computed(object, "title", json!("x")),
        inspector.get_computed(object, "title").map(|_| ()),
    ] {
        assert!(matches!(result, Err(InspectError::UnboundObject(_))));
    }

    inspector.bind(object, type_id).unwrap();
    for result in [
        inspector.set(object, "nope", json!("x")),
        inspector.get(object, "nope").map(|_| ()),
        inspector.reset(object, "nope"),
        inspector.set_computed(object, "nope", json!("x")),
        inspector.get_computed(object, "nope").map(|_| ()),
    ] {
        assert!(matches!(result, Err(InspectError::UnknownAttribute(name)) if name == "nope"));
    }
}

#[test]
fn wrong_kind_is_rejected_for_every_kind() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(4);
    inspector.bind(object, type_id).unwrap();

    let bad: &[(&str, Value)] = &[
        ("visible", json!("true")),
        ("z", json!(1.5)),
        ("title", json!(42)),
        ("tint", json!(123)),
        ("mode", json!(1)),
        ("tags", json!({})),
        ("meta", json!([])),
        ("icon", json!(false)),
    ];
    for (attribute, value) in bad {
        let err = inspector.set(object, attribute, value.clone()).unwrap_err();
        assert!(
            matches!(err, InspectError::InvalidValue { .. }),
            "expected InvalidValue for {attribute}, got {err:?}"
        );
    }

    // Accepted values of each kind.
    inspector.set(object, "visible", json!(false)).unwrap();
    inspector.set(object, "z", json!(-3)).unwrap();
    inspector.set(object, "title", json!("ok")).unwrap();
    inspector.set(object, "opacity", json!(0.5)).unwrap();
    inspector.set(object, "opacity", json!(2)).unwrap();
    inspector.set(object, "tint", json!("#AABBCCDD")).unwrap();
    inspector.set(object, "mode", json!("floating")).unwrap();
    inspector.set(object, "tags", json!(["a", "b"])).unwrap();
    inspector.set(object, "meta", json!({"k": "v"})).unwrap();
    inspector.set(object, "icon", json!("other.png")).unwrap();
}

#[test]
fn read_only_attribute_is_rejected() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(5);
    inspector.bind(object, type_id).unwrap();

    assert!(matches!(
        inspector.set(object, "serial", json!(8)),
        Err(InspectError::ReadOnlyAttribute(name)) if name == "serial"
    ));
    assert!(matches!(
        inspector.set_computed(object, "serial", json!(8)),
        Err(InspectError::ReadOnlyAttribute(_))
    ));
    assert!(matches!(
        inspector.reset(object, "serial"),
        Err(InspectError::ReadOnlyAttribute(_))
    ));
    assert_eq!(inspector.get(object, "serial").unwrap(), json!(7));
}

#[test]
fn color_validation_accepts_only_six_or_eight_hex_digits() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(6);
    inspector.bind(object, type_id).unwrap();

    for valid in ["#000000", "#abcdef", "#AABBCC", "#12345678", "#aBcDeFf0"] {
        inspector.set(object, "tint", json!(valid)).unwrap();
        assert_eq!(inspector.get(object, "tint").unwrap(), json!(valid));
    }
    for invalid in [
        "red",
        "#12345",
        "#1234",
        "#1234567",
        "#123456789",
        "123456",
        "#12x456",
        "#GGHHII",
        "",
    ] {
        assert!(
            matches!(
                inspector.set(object, "tint", json!(invalid)),
                Err(InspectError::InvalidValue { .. })
            ),
            "expected InvalidValue for {invalid:?}"
        );
    }
}

#[test]
fn enum_membership_is_enforced() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(7);
    inspector.bind(object, type_id).unwrap();

    inspector.set(object, "mode", json!("floating")).unwrap();
    assert_eq!(inspector.get(object, "mode").unwrap(), json!("floating"));
    assert!(matches!(
        inspector.set(object, "mode", json!("tiled")),
        Err(InspectError::InvalidValue { .. })
    ));
}

#[test]
fn subscription_fires_once_and_can_be_removed() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(8);
    inspector.bind(object, type_id).unwrap();
    let seen = recorder(&mut inspector);

    inspector.set(object, "title", json!("changed")).unwrap();
    {
        let events = seen.borrow();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].object, object);
        assert_eq!(events[0].attribute, "title");
        assert_eq!(events[0].old, Some(json!("untitled")));
        assert_eq!(events[0].new, Some(json!("changed")));
    }

    let second = {
        let events = seen.borrow();
        events[0].clone()
    };
    assert_eq!(
        second,
        Change {
            object,
            attribute: "title".to_owned(),
            old: Some(json!("untitled")),
            new: Some(json!("changed")),
        }
    );

    let subscriber = {
        // Re-subscribe, then remove only the new subscriber.
        let local = Rc::clone(&seen);
        inspector.subscribe(Box::new(move |change: &Change| {
            local.borrow_mut().push(change.clone());
        }))
    };
    inspector.unsubscribe(subscriber);
    inspector.set(object, "title", json!("again")).unwrap();
    assert_eq!(seen.borrow().len(), 2);
}

#[test]
fn unchanged_value_does_not_notify() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(9);
    inspector.bind(object, type_id).unwrap();
    let seen = recorder(&mut inspector);

    inspector.set(object, "title", json!("untitled")).unwrap();
    assert!(seen.borrow().is_empty());
    inspector.set(object, "title", json!("x")).unwrap();
    inspector.set(object, "title", json!("x")).unwrap();
    assert_eq!(seen.borrow().len(), 1);
}

#[test]
fn reset_notifies_with_default_as_new_value() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(10);
    inspector.bind(object, type_id).unwrap();
    let seen = recorder(&mut inspector);

    inspector.set(object, "title", json!("custom")).unwrap();
    inspector.reset(object, "title").unwrap();
    inspector.reset(object, "title").unwrap();

    let events = seen.borrow();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].old, Some(json!("custom")));
    assert_eq!(events[1].new, Some(json!("untitled")));
}

#[test]
fn computed_values_are_separate_from_source() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(11);
    inspector.bind(object, type_id).unwrap();
    let seen = recorder(&mut inspector);

    assert!(inspector.computed(object).is_none());
    assert_eq!(
        inspector.get_computed(object, "opacity").unwrap(),
        json!(1.0)
    );

    inspector.set(object, "title", json!("source")).unwrap();
    inspector
        .set_computed(object, "title", json!("computed"))
        .unwrap();
    inspector
        .set_computed(object, "opacity", json!(0.25))
        .unwrap();

    assert_eq!(
        inspector.computed(object).unwrap().get("title"),
        Some(&json!("computed"))
    );
    // Computed values never leak into source/autosave.
    assert_eq!(
        inspector.source(object).unwrap().get("title"),
        Some(&json!("source"))
    );
    assert!(inspector.source(object).unwrap().get("opacity").is_none());

    // Computed wins over source, and falls back to source then default.
    assert_eq!(inspector.get(object, "title").unwrap(), json!("source"));
    assert_eq!(
        inspector.get_computed(object, "title").unwrap(),
        json!("computed")
    );
    assert_eq!(
        inspector.get_computed(object, "opacity").unwrap(),
        json!(0.25)
    );
    assert_eq!(inspector.get_computed(object, "z").unwrap(), json!(0));

    assert!(matches!(
        inspector.set_computed(object, "tint", json!("red")),
        Err(InspectError::InvalidValue { .. })
    ));
    // Only source edits notify; computed values are recomputed by the style engine.
    assert_eq!(seen.borrow().len(), 1);
}

#[test]
fn float_values_are_normalized_to_f64() {
    let (mut inspector, type_id) = inspector();
    let object = ObjectId::from_raw(12);
    inspector.bind(object, type_id).unwrap();

    inspector.set(object, "opacity", json!(2)).unwrap();
    assert_eq!(inspector.get(object, "opacity").unwrap(), json!(2.0));
}
