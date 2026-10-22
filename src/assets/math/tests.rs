use super::*;

#[test]
fn vectors_convert_to_and_from_dynamic_values() {
    let vector = Vector3f {
        x: 1.0,
        y: -2.5,
        z: 3.25,
    };
    assert_eq!(Vector3f::from_value(&vector.to_value()).unwrap(), vector);
    assert_eq!(<[f32; 3]>::from(vector), [1.0, -2.5, 3.25]);
}

#[test]
fn color_packing_preserves_rgba_channel_order() {
    let color = ColorRgba::from_rgba(0x12_34_56_78);
    assert_eq!(color.rgba(), 0x12_34_56_78);
    assert_eq!(ColorRgba::default().rgba(), 0x0000_00ff);
}
