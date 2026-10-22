//! Tight sprite masking and UV-based triangle rendering.

use super::*;

pub(super) fn mask_sprite(
    mesh: &SpriteMesh,
    image: &mut RgbaImage,
    pixels_to_units: f64,
    limits: Limits,
) -> Result<()> {
    if mesh.positions.is_empty() {
        return Err(Error::parse("Sprite tight mesh has no vertices"));
    }
    let min_x = mesh
        .positions
        .iter()
        .map(|position| f64::from(position[0]))
        .reduce(f64::min)
        .ok_or_else(|| Error::parse("Sprite tight mesh has no x coordinates"))?;
    let min_y = mesh
        .positions
        .iter()
        .map(|position| f64::from(position[1]))
        .reduce(f64::min)
        .ok_or_else(|| Error::parse("Sprite tight mesh has no y coordinates"))?;
    let mut mask = new_mask(image.width(), image.height())?;
    let mut raster_budget = RasterBudget::new(limits.max_decompressed_size);
    for group in &mesh.triangle_groups {
        for triangle in group {
            let points = triangle_positions(triangle, &mesh.positions)?;
            let points = [
                Point::new(
                    (f64::from(points[0][0]) - min_x) * pixels_to_units,
                    (f64::from(points[0][1]) - min_y) * pixels_to_units,
                ),
                Point::new(
                    (f64::from(points[1][0]) - min_x) * pixels_to_units,
                    (f64::from(points[1][1]) - min_y) * pixels_to_units,
                ),
                Point::new(
                    (f64::from(points[2][0]) - min_x) * pixels_to_units,
                    (f64::from(points[2][1]) - min_y) * pixels_to_units,
                ),
            ];
            fill_triangle_mask(
                &mut mask,
                image.width(),
                image.height(),
                points,
                &mut raster_budget,
            )?;
        }
    }
    for (pixel, keep) in image.as_mut().chunks_exact_mut(4).zip(&mask) {
        if *keep == 0 {
            pixel.fill(0);
        }
    }
    Ok(())
}

pub(super) fn render_sprite_mesh(
    mesh: &SpriteMesh,
    texture: &RgbaImage,
    pixels_to_units: f64,
    limits: Limits,
) -> Result<RgbaImage> {
    if mesh.positions.is_empty() {
        return Err(Error::parse("Sprite tight mesh has no vertices"));
    }
    let uv = mesh
        .uv0
        .as_ref()
        .ok_or_else(|| Error::parse("Sprite tight mesh has no UV coordinates"))?;
    if uv.len() != mesh.positions.len() {
        return Err(Error::parse("Sprite mesh UV and position counts differ"));
    }

    let constant_axis = (0..3)
        .rev()
        .find(|axis| axis_is_constant(&mesh.positions, *axis))
        .ok_or_else(|| Error::unsupported("three-dimensional Sprite mesh rendering"))?;
    let axes = match constant_axis {
        0 => [1usize, 2usize],
        1 => [0usize, 2usize],
        _ => [0usize, 1usize],
    };
    let [x_axis, y_axis] = axes;
    let (min_x, max_x) = coordinate_extent(&mesh.positions, x_axis)?;
    let (min_y, max_y) = coordinate_extent(&mesh.positions, y_axis)?;
    let width = round_dimension((max_x - min_x) * pixels_to_units, "Sprite mesh width")?;
    let height = round_dimension((max_y - min_y) * pixels_to_units, "Sprite mesh height")?;
    let mut sprite = new_rgba_image(width, height, limits, "Sprite tight mesh image")?;
    let mut raster_budget = RasterBudget::new(limits.max_decompressed_size);

    let mut destination_positions = reserve_vec(mesh.positions.len(), "Sprite mesh positions")?;
    for position in &mesh.positions {
        let x = position
            .get(x_axis)
            .copied()
            .ok_or_else(|| Error::parse("Sprite mesh x axis is missing"))?;
        let y = position
            .get(y_axis)
            .copied()
            .ok_or_else(|| Error::parse("Sprite mesh y axis is missing"))?;
        destination_positions.push(Point::new(
            f64::from(round_signed(
                (f64::from(x) - min_x) * pixels_to_units,
                "Sprite mesh x coordinate",
            )?),
            f64::from(round_signed(
                (f64::from(y) - min_y) * pixels_to_units,
                "Sprite mesh y coordinate",
            )?),
        ));
    }
    let mut source_positions = reserve_vec(uv.len(), "Sprite mesh UV coordinates")?;
    for coordinate in uv {
        source_positions.push(Point::new(
            f64::from(round_signed(
                f64::from(coordinate[0]) * f64::from(texture.width()),
                "Sprite mesh source x",
            )?),
            f64::from(round_signed(
                f64::from(coordinate[1]) * f64::from(texture.height()),
                "Sprite mesh source y",
            )?),
        ));
    }

    let first_group = mesh
        .triangle_groups
        .first()
        .ok_or_else(|| Error::parse("Sprite mesh has no triangle groups"))?;
    for triangle in first_group {
        let destination = triangle_points(triangle, &destination_positions)?;
        let source = triangle_points(triangle, &source_positions)?;
        copy_triangle(
            texture,
            source,
            &mut sprite,
            destination,
            &mut raster_budget,
        )?;
    }
    Ok(sprite)
}
fn copy_triangle(
    source_image: &RgbaImage,
    source_triangle: [Point; 3],
    destination_image: &mut RgbaImage,
    destination_triangle: [Point; 3],
    raster_budget: &mut RasterBudget,
) -> Result<()> {
    let Some(bounds) = triangle_bounds(
        destination_triangle,
        destination_image.width(),
        destination_image.height(),
    )?
    else {
        return Ok(());
    };
    raster_budget.charge(bounds)?;
    let determinant = triangle_determinant(destination_triangle);
    if determinant.abs() <= f64::EPSILON {
        return Err(Error::parse("Sprite destination triangle is degenerate"));
    }
    for y in bounds.min_y..=bounds.max_y {
        for x in bounds.min_x..=bounds.max_x {
            let point = Point::new(f64::from(x), f64::from(y));
            let barycentric = barycentric_coordinates(point, destination_triangle, determinant);
            if !inside_triangle(barycentric) {
                continue;
            }
            let source_x = source_triangle[0].x * barycentric[0]
                + source_triangle[1].x * barycentric[1]
                + source_triangle[2].x * barycentric[2];
            let source_y = source_triangle[0].y * barycentric[0]
                + source_triangle[1].y * barycentric[1]
                + source_triangle[2].y * barycentric[2];
            let pixel = sample_nearest(source_image, source_x, source_y)?;
            *checked_pixel_mut(destination_image, x, y, "Sprite triangle destination")? = pixel;
        }
    }
    Ok(())
}

fn sample_nearest(image: &RgbaImage, x: f64, y: f64) -> Result<Rgba<u8>> {
    if !x.is_finite() || !y.is_finite() {
        return Err(Error::parse(
            "Sprite affine transform produced a non-finite coordinate",
        ));
    }
    let x = x.round_ties_even();
    let y = y.round_ties_even();
    if x < 0.0 || y < 0.0 || x >= f64::from(image.width()) || y >= f64::from(image.height()) {
        return Ok(Rgba([0, 0, 0, 0]));
    }
    let x = u32::try_from(x as u64).map_err(|_| Error::Overflow("Sprite sample x"))?;
    let y = u32::try_from(y as u64).map_err(|_| Error::Overflow("Sprite sample y"))?;
    Ok(*checked_pixel(image, x, y, "Sprite triangle source")?)
}
