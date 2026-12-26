//! GameObject component references and scene hierarchy data.

use super::ObjectRef;
use crate::enums::ClassIDType;
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::math::{Quaternionf, Vector3f};
use crate::reference::{ExternalResolver, PPtr};
use crate::value::Value;

/// The hierarchy and local pose shared by Transform and RectTransform.
/// Resolve pointers relative to the file containing this component.
#[derive(Debug, Clone, PartialEq)]
pub struct TransformData {
    pub game_object: PPtr,
    /// Unity's `m_Father` pointer. A null pointer denotes a root transform.
    pub parent: PPtr,
    pub children: Vec<PPtr>,
    pub local_position: Vector3f,
    pub local_rotation: Quaternionf,
    pub local_scale: Vector3f,
}

/// Animator state and references. The avatar and controller may be null.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimatorData {
    pub game_object: PPtr,
    pub enabled: bool,
    pub avatar: PPtr,
    pub controller: PPtr,
}

impl<'a> ObjectRef<'a> {
    /// Reads a GameObject's component pointers in file order, including null slots.
    pub fn component_pointers(&self) -> Result<Vec<PPtr>> {
        let value = self.game_object_value()?;
        let records = component_records(&value, self.file.limits())?;
        collect_pointers(records.map(component_pointer), "GameObject components")
    }

    /// Finds the first non-null component with the exact class ID, without
    /// decoding any component payloads. Pass an [`Environment`](crate::Environment)
    /// or another resolver for references to other files.
    ///
    /// Missing references are skipped while searching. If there is no match,
    /// the first resolution error is returned, or `Ok(None)` if all resolved.
    pub fn component(
        &self,
        class: ClassIDType,
        resolver: &'a dyn ExternalResolver,
    ) -> Result<Option<ObjectRef<'a>>> {
        self.find_component(class, Some(resolver))
    }

    /// Like [`Self::component`] for a standalone file. An external reference
    /// counts as unresolved and will never match a local object by path ID.
    pub fn component_local(&self, class: ClassIDType) -> Result<Option<ObjectRef<'a>>> {
        self.find_component(class, None)
    }

    fn game_object_value(&self) -> Result<Value> {
        if self.class_id() != ClassIDType::GAME_OBJECT.value() {
            return Err(Error::parse("component lookup requires a GameObject"));
        }
        self.parse_value()
    }

    fn find_component(
        &self,
        class: ClassIDType,
        resolver: Option<&'a dyn ExternalResolver>,
    ) -> Result<Option<ObjectRef<'a>>> {
        let value = self.game_object_value()?;
        let mut first_error = None;
        for record in component_records(&value, self.file.limits())? {
            let pointer = component_pointer(record)?;
            if pointer.is_null() {
                continue;
            }
            let result = match resolver {
                Some(resolver) => pointer.resolve(self.file, resolver),
                None => pointer.resolve_local(self.file),
            };
            match result {
                Ok(target) if target.info.class_id == class.value() => {
                    let bundle = if std::ptr::eq(target.file, self.file) {
                        self.bundle
                    } else {
                        None
                    };
                    return Ok(Some(ObjectRef::new(target.info, target.file, bundle)));
                }
                Ok(_) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(None), Err)
    }

    /// Reads the local pose and hierarchy of a Transform or RectTransform.
    pub fn as_transform(&self) -> Result<TransformData> {
        if !matches!(
            ClassIDType(self.class_id()),
            ClassIDType::TRANSFORM | ClassIDType::RECT_TRANSFORM
        ) {
            return Err(Error::parse("expected a Transform or RectTransform"));
        }
        let value = self.parse_value()?;
        let children = value
            .get_array("m_Children")
            .ok_or_else(|| Error::parse("Transform has no m_Children array"))?;
        check_count("Transform child count", children.len(), self.file.limits())?;
        Ok(TransformData {
            game_object: PPtr::from_value(required_field(&value, "m_GameObject")?)?,
            parent: PPtr::from_value(required_field(&value, "m_Father")?)?,
            children: collect_pointers(
                children.iter().map(PPtr::from_value),
                "Transform children",
            )?,
            local_position: Vector3f::from_value(required_field(&value, "m_LocalPosition")?)?,
            local_rotation: Quaternionf::from_value(required_field(&value, "m_LocalRotation")?)?,
            local_scale: Vector3f::from_value(required_field(&value, "m_LocalScale")?)?,
        })
    }

    /// Reads an Animator without resolving its avatar or controller.
    pub fn as_animator(&self) -> Result<AnimatorData> {
        if self.class_id() != ClassIDType::ANIMATOR.value() {
            return Err(Error::parse("expected an Animator"));
        }
        let value = self.parse_value()?;
        let enabled = required_field(&value, "m_Enabled")?;
        let enabled = enabled
            .as_bool()
            .or_else(|| enabled.as_i64().map(|flag| flag != 0))
            .ok_or_else(|| Error::parse("Animator has invalid m_Enabled"))?;
        Ok(AnimatorData {
            game_object: PPtr::from_value(required_field(&value, "m_GameObject")?)?,
            enabled,
            avatar: PPtr::from_value(required_field(&value, "m_Avatar")?)?,
            controller: PPtr::from_value(required_field(&value, "m_Controller")?)?,
        })
    }
}

fn required_field<'a>(value: &'a Value, name: &str) -> Result<&'a Value> {
    value
        .get(name)
        .ok_or_else(|| Error::parse(format!("component is missing {name}")))
}

fn check_count(kind: &'static str, count: usize, limits: Limits) -> Result<()> {
    if count > limits.max_collection_len {
        return Err(Error::limit(kind, count, limits.max_collection_len));
    }
    Ok(())
}

fn collect_pointers(
    records: impl Iterator<Item = Result<PPtr>>,
    kind: &'static str,
) -> Result<Vec<PPtr>> {
    let requested = records.size_hint().0;
    let mut pointers = Vec::new();
    pointers
        .try_reserve_exact(requested)
        .map_err(|_| Error::Allocation { kind, requested })?;
    for record in records {
        pointers.push(record?);
    }
    Ok(pointers)
}

/// Old GameObjects serialize a vector of (class ID, pointer) pairs, decoded
/// as a map. Newer versions use an array of ComponentPair records.
pub(crate) fn component_records(
    game_object: &Value,
    limits: Limits,
) -> Result<impl Iterator<Item = &Value>> {
    let (records, pairs): (&[Value], &[(Value, Value)]) = match game_object.get("m_Component") {
        Some(Value::Array(records)) => (records, &[]),
        Some(Value::Map(pairs)) => (&[], pairs),
        _ => return Err(Error::parse("GameObject is missing m_Component")),
    };
    check_count(
        "GameObject component count",
        records.len() + pairs.len(),
        limits,
    )?;
    Ok(records
        .iter()
        .chain(pairs.iter().map(|(_, pointer)| pointer)))
}

pub(crate) fn component_pointer(value: &Value) -> Result<PPtr> {
    if let Some(pointer) = PPtr::probe(value) {
        return Ok(pointer);
    }
    if let Some((_, second)) = value.as_pair() {
        return PPtr::from_value(second);
    }
    for key in ["component", "m_Component", "second", "data"] {
        if let Some(pointer) = value.get(key) {
            return PPtr::from_value(pointer);
        }
    }
    Err(Error::parse("component record has no PPtr"))
}
