use super::*;
use crate::value::Field;

#[test]
fn integer_packing_crosses_byte_boundaries() {
    let values = [0, 1, 7, 3, 5, 6, 2, 4, 7];
    let packed =
        PackedBitVector::pack_ints(&values, Some(3), &Limits::default()).expect("packing succeeds");
    assert_eq!(packed.unpack_ints().expect("unpacking succeeds"), values);
}

#[test]
fn range_unpack_is_checked() {
    let packed =
        PackedBitVector::pack_ints(&[1, 2, 3], None, &Limits::default()).expect("packing succeeds");
    assert!(packed.unpack_ints_range(2, 2, &Limits::default()).is_err());
}

#[test]
fn range_unpack_starts_mid_byte_without_restarting_the_bitstream() {
    let source: Vec<u64> = (0..20).collect();
    let packed =
        PackedBitVector::pack_ints(&source, Some(5), &Limits::default()).expect("packing succeeds");
    let expected: Vec<u64> = source.iter().copied().skip(3).take(11).collect();
    assert_eq!(
        packed
            .unpack_ints_range(3, 11, &Limits::default())
            .expect("range unpack succeeds"),
        expected
    );
}

#[test]
fn every_integer_width_and_unaligned_range_matches_the_source() {
    let limits = Limits::default();
    for width in 0..=64 {
        let mask = bit_mask(width);
        let source: Vec<u64> = (0..131_u64)
            .map(|index| index.wrapping_mul(0x9e37_79b9_7f4a_7c15) & mask)
            .collect();
        let packed = PackedBitVector::pack_ints(&source, Some(width), &limits).unwrap();
        assert_eq!(packed.unpack_ints().unwrap(), source, "width {width}");

        for start in 0..source.len() {
            let remaining = source.len() - start;
            let count = (start.wrapping_mul(17) % remaining) + 1;
            assert_eq!(
                packed.unpack_ints_range(start, count, &limits).unwrap(),
                source[start..start + count],
                "width {width}, range {start}..{}",
                start + count,
            );
        }
    }

    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<PackedIntIter<'_>>(), 48);
    #[cfg(target_pointer_width = "32")]
    assert!(std::mem::size_of::<PackedIntIter<'_>>() <= 32);
}

#[test]
fn floats_round_trip_with_quantization() {
    let source = [-2.0, -1.0, 0.0, 0.5, 2.0];
    let packed =
        PackedBitVector::pack_floats(&source, 16, &Limits::default()).expect("packing succeeds");
    let decoded = packed.unpack_floats().expect("unpacking succeeds");
    for (actual, expected) in decoded.iter().zip(source) {
        assert!((actual - expected).abs() < 0.001);
    }
}

#[test]
fn zero_bit_float_vector_is_constant() {
    let packed = PackedBitVector {
        num_items: 4,
        range: Some(0.0),
        start: Some(7.25),
        data: Vec::new(),
        bit_size: 0,
    };
    assert_eq!(
        packed.unpack_floats().expect("unpacking succeeds"),
        vec![7.25; 4]
    );
}

#[test]
fn zero_bit_results_obey_array_limits_before_allocating() {
    let packed = PackedBitVector {
        num_items: 4,
        range: None,
        start: None,
        data: Vec::new(),
        bit_size: 0,
    };
    let mut limits = Limits::conservative();
    limits.max_array_len = 3;
    let error = packed
        .unpack_ints_range(0, 4, &limits)
        .expect_err("result limit is enforced");
    assert!(matches!(error, Error::LimitExceeded { .. }));
}

#[test]
fn typetree_byte_data_obeys_limits_before_copying() {
    let value = Value::Struct(vec![
        Field::new("m_NumItems", Value::UInt(1)),
        Field::new("m_BitSize", Value::UInt(8)),
        Field::new("m_Data", Value::Bytes(vec![1, 2, 3, 4])),
    ]);
    let mut limits = Limits::conservative();
    limits.max_array_len = 3;
    let error = PackedBitVector::from_value_with_limits(&value, &limits)
        .expect_err("byte data limit is enforced");
    assert!(matches!(error, Error::LimitExceeded { .. }));
}

#[test]
fn borrowed_view_matches_owned_decoding_and_keeps_byte_storage() {
    let encoded =
        PackedBitVector::pack_floats(&[-2.0, -0.5, 1.25, 3.0], 13, &Limits::default()).unwrap();
    let value = Value::Struct(vec![
        Field::new("m_NumItems", Value::UInt(encoded.num_items as u64)),
        Field::new("m_BitSize", Value::UInt(u64::from(encoded.bit_size))),
        Field::new("m_Data", Value::Bytes(encoded.data.clone())),
        Field::new("m_Range", Value::Float32(encoded.range.unwrap())),
        Field::new("m_Start", Value::Float32(encoded.start.unwrap())),
    ]);
    let source = value.get("m_Data").unwrap().as_bytes().unwrap();
    let view = PackedBitVectorView::from_value(&value).unwrap();

    assert!(matches!(view.data, Cow::Borrowed(_)));
    assert_eq!(view.data.as_ptr(), source.as_ptr());
    let actual = view
        .iter_floats_range(0, view.num_items, &Limits::default())
        .unwrap()
        .collect::<Result<Vec<_>>>()
        .unwrap();
    assert_eq!(actual, encoded.unpack_floats().unwrap());

    let array_value = Value::Struct(vec![
        Field::new("m_NumItems", Value::UInt(3)),
        Field::new("m_BitSize", Value::UInt(8)),
        Field::new(
            "m_Data",
            Value::Array(vec![Value::UInt(4), Value::UInt(5), Value::UInt(6)]),
        ),
    ]);
    let array_view = PackedBitVectorView::from_value(&array_value).unwrap();
    assert!(matches!(array_view.data, Cow::Owned(_)));
    assert_eq!(
        array_view
            .iter_ints_range(0, 3, &Limits::default())
            .unwrap()
            .collect::<Result<Vec<_>>>()
            .unwrap(),
        vec![4, 5, 6]
    );
}
