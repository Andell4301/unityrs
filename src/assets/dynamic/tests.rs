use super::*;
use crate::value::Field;

#[test]
fn pointer_walk_preserves_order_and_nulls() {
    let value = Value::Array(vec![
        PPtr::new(0, 1).to_value(),
        Value::Struct(vec![Field::new("nested", PPtr::new(2, 0).to_value())]),
    ]);
    assert_eq!(
        collect_pptrs(&value, &Limits::default()).unwrap(),
        vec![PPtr::new(0, 1), PPtr::new(2, 0)]
    );
}

#[test]
fn malformed_near_pointer_is_traversed_normally() {
    let value = Value::Struct(vec![
        Field::new("m_FileID", Value::String("bad".into())),
        Field::new("child", PPtr::new(0, 4).to_value()),
    ]);
    assert_eq!(
        collect_pptrs(&value, &Limits::default()).unwrap(),
        vec![PPtr::new(0, 4)]
    );
}
