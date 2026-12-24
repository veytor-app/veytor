//! Areas on a page, in default user space. Arithmetic only, nothing is rendered.

#[derive(Debug, Clone, Copy)]
pub(super) struct Point {
    pub(super) x: f64,
    pub(super) y: f64,
}

/// A transformation matrix `[a b c d e f]`, as PDF writes it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Matrix(pub(super) [f64; 6]);

impl Matrix {
    pub(super) const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    pub(super) fn translation(x: f64, y: f64) -> Self {
        Self([1.0, 0.0, 0.0, 1.0, x, y])
    }

    /// `self` applied first, then `next`.
    pub(super) fn then(self, next: Self) -> Self {
        let [a, b, c, d, e, f] = self.0;
        let [g, h, i, j, k, l] = next.0;
        Self([
            a * g + b * i,
            a * h + b * j,
            c * g + d * i,
            c * h + d * j,
            e * g + f * i + k,
            e * h + f * j + l,
        ])
    }

    pub(super) fn apply(self, x: f64, y: f64) -> Point {
        let [a, b, c, d, e, f] = self.0;
        Point {
            x: a * x + c * y + e,
            y: b * x + d * y + f,
        }
    }

    /// The box `left..right` by `bottom..top` after this transformation.
    pub(super) fn quad(self, left: f64, bottom: f64, right: f64, top: f64) -> [Point; 4] {
        [
            self.apply(left, bottom),
            self.apply(right, bottom),
            self.apply(right, top),
            self.apply(left, top),
        ]
    }
}

/// Points spread inside a quad. Its edges are left out, so that two areas that only touch do
/// not overlap.
pub(super) fn samples(quad: &[Point; 4]) -> impl Iterator<Item = Point> {
    const STEPS: [f64; 5] = [0.05, 0.275, 0.5, 0.725, 0.95];
    let [origin, right, _, up] = *quad;
    STEPS.into_iter().flat_map(move |u| {
        STEPS.into_iter().map(move |v| Point {
            x: origin.x + (right.x - origin.x) * u + (up.x - origin.x) * v,
            y: origin.y + (right.y - origin.y) * u + (up.y - origin.y) * v,
        })
    })
}

/// The straight segments a curve is read as.
pub(super) const CURVE_SEGMENTS: usize = 8;

/// The points after `from` along the cubic Bezier curve with these control points.
pub(super) fn curve(
    from: Point,
    first: Point,
    second: Point,
    to: Point,
) -> impl Iterator<Item = Point> {
    (1..=CURVE_SEGMENTS).map(move |step| {
        #[expect(
            clippy::cast_precision_loss,
            reason = "a handful of steps is exact in an f64"
        )]
        let t = step as f64 / CURVE_SEGMENTS as f64;
        let u = 1.0 - t;
        let weights = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
        let mix = |of: fn(Point) -> f64| {
            [from, first, second, to]
                .into_iter()
                .zip(weights)
                .map(|(point, weight)| of(point) * weight)
                .sum()
        };
        Point {
            x: mix(|point| point.x),
            y: mix(|point| point.y),
        }
    })
}

/// A path as its subpaths, each a polygon, and whether it is filled by the even-odd rule
/// rather than by the nonzero winding one.
#[derive(Debug, Clone, Default)]
pub(super) struct Path(pub(super) Vec<Vec<Point>>, pub(super) bool);

impl Path {
    pub(super) fn of_quad(quad: [Point; 4]) -> Self {
        Self(vec![quad.to_vec()], false)
    }

    /// Containment by the rule of the path.
    pub(super) fn contains(&self, point: Point) -> bool {
        // How often the edges crossed wind around the point, and whether they are odd.
        let mut winding = 0_i32;
        let mut odd = false;
        for polygon in &self.0 {
            let Some(mut previous) = polygon.last() else {
                continue;
            };
            for next in polygon {
                if (next.y > point.y) != (previous.y > point.y) {
                    let cross =
                        (previous.x - next.x) * (point.y - next.y) / (previous.y - next.y) + next.x;
                    if point.x < cross {
                        odd = !odd;
                        winding += if next.y > previous.y { 1 } else { -1 };
                    }
                }
                previous = next;
            }
        }
        if self.1 { odd } else { winding != 0 }
    }

    pub(super) fn coverage(&self, quad: &[Point; 4]) -> Coverage {
        let inside = samples(quad).filter(|point| self.contains(*point)).count();
        match inside {
            0 => Coverage::Outside,
            25 => Coverage::Inside,
            _ => Coverage::Partly,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Coverage {
    Outside,
    Partly,
    Inside,
}
