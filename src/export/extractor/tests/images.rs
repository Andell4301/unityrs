use super::*;
use crate::enums::TextureFormat;
use crate::environment::{EnvironmentEntry, EnvironmentFile};
use crate::typetree::{Node, TypeTree};
use image::ImageFormat;

fn branch(kind: &str, name: &str, children: Vec<Node>) -> Node {
    let mut node = Node::new(kind, name);
    node.children = children;
    node
}

fn sprite_file(red: u8) -> Result<SerializedFile> {
    let mut file = serialized_file_with_objects(&[
        ClassIDType::TEXTURE2_D,
        ClassIDType::TEXTURE2_D,
        ClassIDType::SPRITE,
        ClassIDType::SPRITE,
        ClassIDType::SPRITE,
    ]);
    let pointer = |name| {
        branch(
            "PPtr<Texture2D>",
            name,
            vec![
                Node::new("int", "m_FileID"),
                Node::new("SInt64", "m_PathID"),
            ],
        )
    };
    let texture = branch(
        "Texture2D",
        "Base",
        vec![
            Node::new("string", "m_Name"),
            Node::new("int", "m_Width"),
            Node::new("int", "m_Height"),
            Node::new("int", "m_TextureFormat"),
            Node::new("TypelessData", "image data"),
        ],
    );
    let rect = branch(
        "Rectf",
        "textureRect",
        vec![
            Node::new("int", "x"),
            Node::new("int", "y"),
            Node::new("int", "width"),
            Node::new("int", "height"),
        ],
    );
    let sprite = branch(
        "Sprite",
        "Base",
        vec![
            Node::new("string", "m_Name"),
            branch(
                "SpriteRenderData",
                "m_RD",
                vec![
                    pointer("texture"),
                    pointer("alphaTexture"),
                    Node::new("unsigned int", "settingsRaw"),
                    rect,
                ],
            ),
        ],
    );
    for ty in &mut file.types {
        let root = if ty.class_id == ClassIDType::SPRITE.value() {
            &sprite
        } else {
            &texture
        };
        ty.tree = Some(TypeTree {
            nodes: vec![root.clone()],
        });
    }
    for (id, name, pixels) in [
        (1, "page.tga", vec![red, 5, 6, 7, 8, 9, 10, 11]),
        (2, "alpha.bmp", vec![12, 0, 0, 0, 13, 0, 0, 0]),
    ] {
        file.write_object_value(
            id,
            &Value::Struct(vec![
                Field::new("m_Name", Value::String(name.into())),
                Field::new("m_Width", Value::Int(2)),
                Field::new("m_Height", Value::Int(1)),
                Field::new(
                    "m_TextureFormat",
                    Value::Int(TextureFormat::RGBA32.value().into()),
                ),
                Field::new("image data", Value::Bytes(pixels)),
            ]),
        )?;
    }
    for (id, name, x, alpha) in [
        (3, "left.tga", 0, 2),
        (4, "right.bmp", 1, 2),
        (5, "plain.ktx", 0, 0),
    ] {
        let rect = Value::Struct(vec![
            Field::new("x", Value::Int(x)),
            Field::new("y", Value::Int(0)),
            Field::new("width", Value::Int(1)),
            Field::new("height", Value::Int(1)),
        ]);
        let data = Value::Struct(vec![
            Field::new("texture", PPtr::new(0, 1).to_value()),
            Field::new("alphaTexture", PPtr::new(0, alpha).to_value()),
            Field::new("settingsRaw", Value::UInt(2)),
            Field::new("textureRect", rect),
        ]);
        file.write_object_value(
            id,
            &Value::Struct(vec![
                Field::new("m_Name", Value::String(name.into())),
                Field::new("m_RD", data),
            ]),
        )?;
    }
    Ok(file)
}

#[test]
fn shared_pages_preserve_each_sprite_crop_alpha_and_file_identity() -> Result<()> {
    let mut environment = Environment::new();
    for red in [1, 2] {
        environment.entries.push(EnvironmentEntry {
            name: format!("{red}.assets"),
            file: EnvironmentFile::Serialized(sprite_file(red)?),
        });
    }
    let options = ExtractOptions {
        use_container: false,
        continue_on_error: false,
        ..ExtractOptions::default()
    };
    let report = extract_assets(&environment, options, None)?;
    assert_eq!(report.assets.len(), 6);
    for asset in report.assets {
        let red = if asset.source_file == "1.assets" {
            1
        } else {
            2
        };
        let (format, expected) = match asset.path_id {
            3 => (ImageFormat::Tga, [red, 5, 6, 12]),
            4 => (ImageFormat::Bmp, [8, 9, 10, 13]),
            5 => (ImageFormat::Png, [red, 5, 6, 7]),
            _ => panic!("sprite texture was exported separately"),
        };
        assert_eq!(ImageFormat::from_path(asset.relative_path).unwrap(), format);
        let image = image::load_from_memory_with_format(&asset.data, format).unwrap();
        assert_eq!(image.to_rgba8().as_raw(), &expected);
    }

    // Without the owning sprites, the page and alpha textures are exported.
    let only_textures =
        |ctx: AssetFilterContext<'_>| ctx.object.class_id == ClassIDType::TEXTURE2_D.value();
    let textures = extract_assets_with_filter(&environment, options, None, &only_textures)?;
    assert_eq!(textures.assets.len(), 4);
    for asset in textures.assets {
        let format = ImageFormat::from_path(asset.relative_path).unwrap();
        let image = image::load_from_memory_with_format(&asset.data, format).unwrap();
        assert_eq!(image.width(), 2);
    }
    Ok(())
}

#[test]
fn encoded_size_failures_respect_extraction_error_policy() -> Result<()> {
    // The 2x1 RGBA page fits, but the encoded image headers do not.
    let mut environment = Environment::with_limits(Limits {
        max_decompressed_size: 8,
        ..Limits::default()
    });
    environment.entries.push(EnvironmentEntry {
        name: "sample.assets".into(),
        file: EnvironmentFile::Serialized(sprite_file(5)?),
    });
    let mut options = ExtractOptions {
        use_container: false,
        ..ExtractOptions::default()
    };
    let report = extract_assets(&environment, options, None)?;
    assert!(report.assets.is_empty());
    assert_eq!(report.failures.len(), 5);
    options.continue_on_error = false;
    assert!(matches!(
        extract_assets(&environment, options, None),
        Err(Error::LimitExceeded {
            kind: "encoded image size",
            ..
        })
    ));
    Ok(())
}
