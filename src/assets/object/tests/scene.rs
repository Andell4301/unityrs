use super::*;
use crate::enums::ClassIDType;
use crate::environment::{EnvironmentEntry, EnvironmentFile};
use crate::math::{Quaternionf, Vector2f, Vector3f};
use crate::reader::ByteOrder;
use crate::reference::PPtr;
use crate::serialized::FileIdentifier;
use crate::value::Field;
use crate::writer::Writer;

const VERSION: &str = "2022.3.62f2";

// A stripped v17 file with one object per type and path IDs starting at 1.
// Write payloads through the real version-specific class database.
pub(super) fn scene_file(version: &str, classes: &[ClassIDType]) -> Result<SerializedFile> {
    let mut file = Writer::new(ByteOrder::Little);
    file.write_zeros(20)?;
    file.write_cstring(version)?;
    file.write_i32(13)?;
    file.write_bool(false)?;
    file.write_i32(classes.len() as i32)?;
    for class in classes {
        file.write_i32(class.value())?;
        file.write_bool(false)?;
        file.write_i16(-1)?;
        file.write_zeros(16)?;
    }
    file.write_i32(classes.len() as i32)?;
    for index in 0..classes.len() {
        file.align(4)?;
        file.write_i64(index as i64 + 1)?;
        file.write_zeros(8)?; // offset and size
        file.write_i32(index as i32)?;
    }
    file.write_zeros(9)?; // scripts, externals, user information
    let size = file.len() as u32;
    file.seek(0)?;
    file.order = ByteOrder::Big;
    for field in [size - 20, size, 17, size] {
        file.write_u32(field)?;
    }
    SerializedFile::from_bytes(file.into_inner())
}

fn game_object(components: Value) -> Value {
    Value::Struct(vec![
        Field::new("m_Component", components),
        Field::new("m_Layer", Value::UInt(0)),
        Field::new("m_Name", Value::String("Player".into())),
        Field::new("m_Tag", Value::UInt(0)),
        Field::new("m_IsActive", Value::Bool(true)),
    ])
}

fn component_array(pointers: &[PPtr]) -> Value {
    Value::Array(
        pointers
            .iter()
            .map(|p| Value::Struct(vec![Field::new("component", p.to_value())]))
            .collect(),
    )
}

#[test]
fn modern_components_preserve_order_nulls_and_local_bundle_context() -> Result<()> {
    let mut file = scene_file(
        VERSION,
        &[
            ClassIDType::GAME_OBJECT,
            ClassIDType::TRANSFORM,
            ClassIDType::MESH_RENDERER,
            ClassIDType::MESH_RENDERER,
        ],
    )?;
    let pointers = [
        PPtr::default(),
        PPtr::new(0, 2),
        PPtr::new(0, 4),
        PPtr::new(0, 3),
    ];
    file.write_object_value(1, &game_object(component_array(&pointers)))?;
    let bundle = UnityBundle::new_unityfs(7, "5.x.x", VERSION);
    let object = ObjectRef::new(file.object(1).unwrap(), &file, Some(&bundle));
    assert_eq!(object.component_pointers()?, pointers);
    assert_eq!(object.as_game_object()?.component_path_ids, [2, 4, 3]);
    let renderer = object.component_local(ClassIDType::MESH_RENDERER)?.unwrap();
    assert_eq!(renderer.path_id(), 4);
    assert!(std::ptr::eq(renderer.bundle().unwrap(), &bundle));
    assert!(object.component_local(ClassIDType::ANIMATOR)?.is_none());
    assert!(renderer.component_pointers().is_err());
    assert!(object.as_transform().is_err());
    assert!(object.as_animator().is_err());
    Ok(())
}

#[test]
fn legacy_transform_and_modern_rect_transform_share_the_pose_fields() -> Result<()> {
    let transform = PPtr::new(0, 2);
    let pairs = Value::Map(vec![(Value::Int(4), transform.to_value())]);
    let position = Vector3f::from([2.0, -3.0, 4.0]);
    let rotation = Quaternionf::from([0.0, 0.0, 0.0, 1.0]);
    let scale = Vector3f::from([1.0, 2.0, 1.0]);
    let child = PPtr::new(1, -99);
    for (version, class, components) in [
        ("4.7.0f1", ClassIDType::TRANSFORM, pairs),
        (
            VERSION,
            ClassIDType::RECT_TRANSFORM,
            component_array(&[transform]),
        ),
    ] {
        let mut file = scene_file(version, &[ClassIDType::GAME_OBJECT, class])?;
        file.write_object_value(1, &game_object(components))?;
        let mut fields = vec![
            Field::new("m_GameObject", PPtr::new(0, 1).to_value()),
            Field::new("m_LocalRotation", rotation.to_value()),
            Field::new("m_LocalPosition", position.to_value()),
            Field::new("m_LocalScale", scale.to_value()),
            Field::new("m_Children", Value::Array(vec![child.to_value()])),
            Field::new("m_Father", PPtr::default().to_value()),
        ];
        if class == ClassIDType::RECT_TRANSFORM {
            for field in [
                "m_AnchorMin",
                "m_AnchorMax",
                "m_AnchoredPosition",
                "m_SizeDelta",
                "m_Pivot",
            ] {
                fields.push(Field::new(field, Vector2f::default().to_value()));
            }
        }
        file.write_object_value(2, &Value::Struct(fields))?;
        let object = file.object_ref(1).unwrap();
        assert_eq!(object.component_pointers()?, [transform]);
        let component = object.component_local(class)?.unwrap();
        let pose = component.as_transform()?;
        assert_eq!(pose.local_position, position);
        assert_eq!(pose.local_rotation, rotation);
        assert_eq!(pose.local_scale, scale);
        assert_eq!(pose.game_object, PPtr::new(0, 1));
        assert_eq!(pose.children, [child]);
        assert!(pose.parent.is_null());
    }
    Ok(())
}

#[test]
fn external_animator_uses_its_own_file_despite_equal_local_path_id() -> Result<()> {
    let mut file = scene_file(
        VERSION,
        &[ClassIDType::GAME_OBJECT, ClassIDType::MESH_FILTER],
    )?;
    file.externals.push(FileIdentifier {
        temp_empty: None,
        guid: None,
        kind: None,
        path: "other.assets".into(),
    });
    let pointers = [PPtr::new(1, 2), PPtr::new(0, 2)];
    file.write_object_value(1, &game_object(component_array(&pointers)))?;
    let mut other = scene_file(VERSION, &[ClassIDType::GAME_OBJECT, ClassIDType::ANIMATOR])?;
    let controller = PPtr::new(2, i64::MAX);
    other.write_object_value(
        2,
        &Value::Struct(vec![
            Field::new("m_GameObject", PPtr::new(0, 1).to_value()),
            Field::new("m_Enabled", Value::UInt(1)),
            Field::new("m_Avatar", PPtr::default().to_value()),
            Field::new("m_Controller", controller.to_value()),
            Field::new("m_CullingMode", Value::Int(0)),
            Field::new("m_UpdateMode", Value::Int(0)),
            Field::new("m_ApplyRootMotion", Value::Bool(false)),
            Field::new("m_LinearVelocityBlending", Value::Bool(false)),
            Field::new("m_StabilizeFeet", Value::Bool(false)),
            Field::new("m_HasTransformHierarchy", Value::Bool(true)),
            Field::new("m_AllowConstantClipSamplingOptimization", Value::Bool(true)),
            Field::new("m_KeepAnimatorStateOnDisable", Value::Bool(false)),
            Field::new("m_WriteDefaultValuesOnDisable", Value::Bool(false)),
        ]),
    )?;
    let mut environment = Environment::new();
    environment.entries.push(EnvironmentEntry {
        name: "other.assets".into(),
        file: EnvironmentFile::Serialized(other),
    });
    let object = file.object_ref(1).unwrap();
    assert_eq!(object.component_pointers()?, pointers);
    assert!(object.component_local(ClassIDType::ANIMATOR).is_err());
    assert!(object.component_local(ClassIDType::MESH_FILTER)?.is_some());
    let component = object
        .component(ClassIDType::ANIMATOR, &environment)?
        .unwrap();
    let animator = component.as_animator()?;
    assert_eq!(animator.game_object, PPtr::new(0, 1));
    assert!(animator.enabled && animator.avatar.is_null());
    assert_eq!(animator.controller, controller);
    assert!(
        object
            .component(ClassIDType::ANIMATION, &environment)?
            .is_none()
    );
    Ok(())
}

#[test]
fn component_records_reject_missing_pointers_and_respect_limits() {
    assert!(component_pointer(&Value::Struct(vec![])).is_err());
    let limits = Limits {
        max_collection_len: 0,
        ..Limits::default()
    };
    let value = game_object(component_array(&[PPtr::new(0, 3)]));
    assert!(matches!(
        component_records(&value, limits),
        Err(Error::LimitExceeded { .. })
    ));
}
