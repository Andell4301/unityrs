//! Bounded triangle rasterization and Pillow-compatible polygon masks.

use super::*;

pub(super) fn fill_triangle_mask(
    mask: &mut [u8],
    width: u32,
    height: u32,
    triangle: [Point; 3],
    raster_budget: &mut RasterBudget,
) -> Result<()> {
    if width == 0 || height == 0 {
        return Ok(());
    }

    let [first, second, third] = triangle;
    let first = PolygonPoint::from_point(first)?;
    let second = PolygonPoint::from_point(second)?;
    let third = PolygonPoint::from_point(third)?;
    let edges = [
        PolygonEdge::new(first, second)?,
        PolygonEdge::new(second, third)?,
        PolygonEdge::new(third, first)?,
    ];
    let width = i32::try_from(width).map_err(|_| Error::Overflow("Sprite mask width"))?;
    let height = i32::try_from(height).map_err(|_| Error::Overflow("Sprite mask height"))?;
    let Some(bounds) = polygon_bounds(&edges, width, height)? else {
        return Ok(());
    };
    raster_budget.charge(bounds)?;

    let mut minimum_y = height
        .checked_sub(1)
        .ok_or(Error::Overflow("Sprite mask height"))?;
    let mut maximum_y = 0;
    for edge in &edges {
        minimum_y = minimum_y.min(edge.ymin);
        maximum_y = maximum_y.max(edge.ymax);
        if edge.is_horizontal() {
            draw_mask_horizontal_line(mask, width, height, edge.xmin, edge.ymin, edge.xmax)?;
        }
    }

    minimum_y = minimum_y.max(0);
    maximum_y = maximum_y.min(height);
    if minimum_y > maximum_y {
        return Ok(());
    }

    let mut intersections = reserve_vec(6, "Sprite polygon intersections")?;
    for y in minimum_y..=maximum_y {
        intersections.clear();
        for (edge_index, current) in edges
            .iter()
            .filter(|edge| !edge.is_horizontal())
            .enumerate()
        {
            if y < current.ymin || y > current.ymax {
                continue;
            }

            let mut current_x = current.intersection(y)?;
            intersections.push(current_x);
            if y == current.ymax && y < maximum_y {
                intersections.push(current_x);
            } else if (y == current.ymin || y == current.ymax) && current.dx != 0.0 {
                for other in edges
                    .iter()
                    .filter(|edge| !edge.is_horizontal())
                    .take(edge_index)
                {
                    if (y != other.ymin && y != other.ymax) || other.dx == 0.0 {
                        continue;
                    }
                    if current_x.round() != other.intersection(y)?.round() {
                        continue;
                    }

                    let offset = if y == current.ymax { -1 } else { 1 };
                    let adjacent_y = y
                        .checked_add(offset)
                        .ok_or(Error::Overflow("Sprite polygon scanline"))?;
                    let adjacent_x = current.intersection(adjacent_y)?;
                    if adjacent_y >= other.ymin && adjacent_y <= other.ymax {
                        let other_adjacent_x = other.intersection(adjacent_y)?;
                        if current_x > adjacent_x + 1.0 && current_x > other_adjacent_x + 1.0 {
                            current_x = adjacent_x.max(other_adjacent_x).round() + 1.0;
                        } else if current_x < adjacent_x - 1.0 && current_x < other_adjacent_x - 1.0
                        {
                            current_x = adjacent_x.min(other_adjacent_x).round() - 1.0;
                        }
                        let value = intersections.last_mut().ok_or_else(|| {
                            Error::parse("Sprite polygon intersection is missing")
                        })?;
                        *value = current_x;
                        break;
                    }
                }
            }
        }

        intersections.sort_by(f32::total_cmp);
        for pair in intersections.chunks_exact(2) {
            let [left, right] = pair else {
                return Err(Error::parse("Sprite polygon intersection pair is invalid"));
            };
            draw_mask_horizontal_line(
                mask,
                width,
                height,
                pillow_round_up(*left)?,
                y,
                pillow_round_down(*right)?,
            )?;
        }
    }
    Ok(())
}

fn polygon_bounds(
    edges: &[PolygonEdge; 3],
    width: i32,
    height: i32,
) -> Result<Option<TriangleBounds>> {
    let minimum_x = edges
        .iter()
        .map(|edge| edge.xmin)
        .min()
        .ok_or_else(|| Error::parse("Sprite polygon has no x coordinates"))?;
    let maximum_x = edges
        .iter()
        .map(|edge| edge.xmax)
        .max()
        .ok_or_else(|| Error::parse("Sprite polygon has no x coordinates"))?;
    let minimum_y = edges
        .iter()
        .map(|edge| edge.ymin)
        .min()
        .ok_or_else(|| Error::parse("Sprite polygon has no y coordinates"))?;
    let maximum_y = edges
        .iter()
        .map(|edge| edge.ymax)
        .max()
        .ok_or_else(|| Error::parse("Sprite polygon has no y coordinates"))?;
    if maximum_x < 0 || maximum_y < 0 || minimum_x >= width || minimum_y >= height {
        return Ok(None);
    }
    let last_x = width
        .checked_sub(1)
        .ok_or(Error::Overflow("Sprite polygon width"))?;
    let last_y = height
        .checked_sub(1)
        .ok_or(Error::Overflow("Sprite polygon height"))?;
    Ok(Some(TriangleBounds {
        min_x: u32::try_from(minimum_x.max(0))
            .map_err(|_| Error::Overflow("Sprite polygon minimum x"))?,
        min_y: u32::try_from(minimum_y.max(0))
            .map_err(|_| Error::Overflow("Sprite polygon minimum y"))?,
        max_x: u32::try_from(maximum_x.min(last_x))
            .map_err(|_| Error::Overflow("Sprite polygon maximum x"))?,
        max_y: u32::try_from(maximum_y.min(last_y))
            .map_err(|_| Error::Overflow("Sprite polygon maximum y"))?,
    }))
}

#[derive(Debug, Clone, Copy)]
struct PolygonPoint {
    x: i32,
    y: i32,
}

impl PolygonPoint {
    fn from_point(point: Point) -> Result<Self> {
        Ok(Self {
            x: truncate_polygon_coordinate(point.x, "Sprite polygon x")?,
            y: truncate_polygon_coordinate(point.y, "Sprite polygon y")?,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct PolygonEdge {
    x0: i32,
    y0: i32,
    xmin: i32,
    ymin: i32,
    xmax: i32,
    ymax: i32,
    dx: f32,
}

impl PolygonEdge {
    fn new(first: PolygonPoint, second: PolygonPoint) -> Result<Self> {
        let dx = if first.y == second.y {
            0.0
        } else {
            let numerator = second
                .x
                .checked_sub(first.x)
                .ok_or(Error::Overflow("Sprite polygon edge x"))?;
            let denominator = second
                .y
                .checked_sub(first.y)
                .ok_or(Error::Overflow("Sprite polygon edge y"))?;
            numerator as f32 / denominator as f32
        };
        Ok(Self {
            x0: first.x,
            y0: first.y,
            xmin: first.x.min(second.x),
            ymin: first.y.min(second.y),
            xmax: first.x.max(second.x),
            ymax: first.y.max(second.y),
            dx,
        })
    }

    const fn is_horizontal(self) -> bool {
        self.ymin == self.ymax
    }

    fn intersection(self, y: i32) -> Result<f32> {
        let offset = y
            .checked_sub(self.y0)
            .ok_or(Error::Overflow("Sprite polygon intersection y"))?;
        let product = offset as f32 * self.dx;
        Ok(product + self.x0 as f32)
    }
}

fn truncate_polygon_coordinate(value: f64, kind: &'static str) -> Result<i32> {
    if !value.is_finite() {
        return Err(Error::parse(format!("{kind} is non-finite")));
    }
    let value = value.trunc();
    if value < f64::from(i32::MIN) || value > f64::from(i32::MAX) {
        return Err(Error::Overflow(kind));
    }
    Ok(value as i32)
}

fn pillow_round_up(value: f32) -> Result<i32> {
    let rounded = if value >= 0.0 {
        (value + 0.5).floor()
    } else {
        -(value.abs() + 0.5).floor()
    };
    checked_polygon_round(rounded)
}

fn pillow_round_down(value: f32) -> Result<i32> {
    let rounded = if value >= 0.0 {
        (value - 0.5).ceil()
    } else {
        -(value.abs() - 0.5).ceil()
    };
    checked_polygon_round(rounded)
}

fn checked_polygon_round(value: f32) -> Result<i32> {
    let value = f64::from(value);
    if !value.is_finite() || value < f64::from(i32::MIN) || value > f64::from(i32::MAX) {
        return Err(Error::Overflow("Sprite polygon intersection"));
    }
    Ok(value as i32)
}

fn draw_mask_horizontal_line(
    mask: &mut [u8],
    width: i32,
    height: i32,
    mut x0: i32,
    y: i32,
    mut x1: i32,
) -> Result<()> {
    if y < 0 || y >= height {
        return Ok(());
    }
    if x0 < 0 {
        x0 = 0;
    } else if x0 >= width {
        return Ok(());
    }
    if x1 < 0 {
        return Ok(());
    } else if x1 >= width {
        x1 = width
            .checked_sub(1)
            .ok_or(Error::Overflow("Sprite mask width"))?;
    }
    if x0 > x1 {
        return Ok(());
    }

    let width = u32::try_from(width).map_err(|_| Error::Overflow("Sprite mask width"))?;
    let y = u32::try_from(y).map_err(|_| Error::Overflow("Sprite mask y"))?;
    let x0 = u32::try_from(x0).map_err(|_| Error::Overflow("Sprite mask start x"))?;
    let x1 = u32::try_from(x1).map_err(|_| Error::Overflow("Sprite mask end x"))?;
    let start = mask_index(width, x0, y)?;
    let end = mask_index(width, x1, y)?
        .checked_add(1)
        .ok_or(Error::Overflow("Sprite mask line range"))?;
    mask.get_mut(start..end)
        .ok_or_else(|| Error::parse("Sprite mask line is out of bounds"))?
        .fill(1);
    Ok(())
}
pub(super) fn triangle_bounds(
    triangle: [Point; 3],
    width: u32,
    height: u32,
) -> Result<Option<TriangleBounds>> {
    if width == 0 || height == 0 {
        return Ok(None);
    }
    if triangle
        .iter()
        .any(|point| !point.x.is_finite() || !point.y.is_finite())
    {
        return Err(Error::parse(
            "Sprite triangle contains a non-finite coordinate",
        ));
    }
    let min_x = triangle
        .iter()
        .map(|point| point.x)
        .reduce(f64::min)
        .ok_or_else(|| Error::parse("Sprite triangle has no x coordinates"))?;
    let max_x = triangle
        .iter()
        .map(|point| point.x)
        .reduce(f64::max)
        .ok_or_else(|| Error::parse("Sprite triangle has no x coordinates"))?;
    let min_y = triangle
        .iter()
        .map(|point| point.y)
        .reduce(f64::min)
        .ok_or_else(|| Error::parse("Sprite triangle has no y coordinates"))?;
    let max_y = triangle
        .iter()
        .map(|point| point.y)
        .reduce(f64::max)
        .ok_or_else(|| Error::parse("Sprite triangle has no y coordinates"))?;
    if max_x < 0.0 || max_y < 0.0 || min_x >= f64::from(width) || min_y >= f64::from(height) {
        return Ok(None);
    }
    let min_x = clamp_floor(min_x, width)?;
    let max_x = clamp_ceil(max_x, width)?;
    let min_y = clamp_floor(min_y, height)?;
    let max_y = clamp_ceil(max_y, height)?;
    Ok(Some(TriangleBounds {
        min_x,
        min_y,
        max_x,
        max_y,
    }))
}

fn clamp_floor(value: f64, dimension: u32) -> Result<u32> {
    let maximum = dimension
        .checked_sub(1)
        .ok_or(Error::Overflow("Sprite raster dimension"))?;
    let value = value.floor().clamp(0.0, f64::from(maximum));
    u32::try_from(value as u64).map_err(|_| Error::Overflow("Sprite raster coordinate"))
}

fn clamp_ceil(value: f64, dimension: u32) -> Result<u32> {
    let maximum = dimension
        .checked_sub(1)
        .ok_or(Error::Overflow("Sprite raster dimension"))?;
    let value = value.ceil().clamp(0.0, f64::from(maximum));
    u32::try_from(value as u64).map_err(|_| Error::Overflow("Sprite raster coordinate"))
}

pub(super) fn triangle_determinant(triangle: [Point; 3]) -> f64 {
    (triangle[1].y - triangle[2].y) * (triangle[0].x - triangle[2].x)
        + (triangle[2].x - triangle[1].x) * (triangle[0].y - triangle[2].y)
}

pub(super) fn barycentric_coordinates(
    point: Point,
    triangle: [Point; 3],
    determinant: f64,
) -> [f64; 3] {
    let first = ((triangle[1].y - triangle[2].y) * (point.x - triangle[2].x)
        + (triangle[2].x - triangle[1].x) * (point.y - triangle[2].y))
        / determinant;
    let second = ((triangle[2].y - triangle[0].y) * (point.x - triangle[2].x)
        + (triangle[0].x - triangle[2].x) * (point.y - triangle[2].y))
        / determinant;
    [first, second, 1.0 - first - second]
}

pub(super) fn inside_triangle(weights: [f64; 3]) -> bool {
    const EPSILON: f64 = 1e-9;
    weights
        .iter()
        .all(|weight| *weight >= -EPSILON && *weight <= 1.0 + EPSILON)
}

pub(super) fn new_mask(width: u32, height: u32) -> Result<Vec<u8>> {
    let length = image_pixel_count(width, height)?;
    let mut mask = Vec::new();
    mask.try_reserve_exact(length)
        .map_err(|_| Error::Allocation {
            kind: "Sprite mask",
            requested: length,
        })?;
    mask.resize(length, 0);
    Ok(mask)
}

fn mask_index(width: u32, x: u32, y: u32) -> Result<usize> {
    let width = usize::try_from(width).map_err(|_| Error::Overflow("Sprite mask width"))?;
    let x = usize::try_from(x).map_err(|_| Error::Overflow("Sprite mask x"))?;
    let y = usize::try_from(y).map_err(|_| Error::Overflow("Sprite mask y"))?;
    y.checked_mul(width)
        .and_then(|value| value.checked_add(x))
        .ok_or(Error::Overflow("Sprite mask index"))
}

#[cfg(test)]
pub(super) fn mask_value(mask: &[u8], width: u32, x: u32, y: u32) -> Result<bool> {
    let index = mask_index(width, x, y)?;
    mask.get(index)
        .copied()
        .map(|value| value != 0)
        .ok_or_else(|| Error::parse("Sprite mask read is out of bounds"))
}
