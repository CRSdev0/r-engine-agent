//! CFrame arithmetic for the 3D world (single precision, as Roblox's CFrame): conversions between
//! the engine's stored `dom::CFrame` and glam transforms, the Euler angle forms Roblox reads
//! (Orientation: `CFrame:ToOrientation()`, YXZ; Rotation: `CFrame:ToEulerAnglesXYZ()`, XYZ), and
//! the values scripts see.

use std::rc::Rc;

use glam::{Affine3A, Mat3, Vec3, Vec3A};
use rbx_dom_weak::types::{self as dom, Variant};

use crate::value::Value;

pub fn to_affine(cframe: &dom::CFrame) -> Affine3A {
    let o = &cframe.orientation;
    // rbx-dom's Matrix3 holds rows
    let matrix = Mat3::from_cols(Vec3::new(o.x.x, o.y.x, o.z.x), Vec3::new(o.x.y, o.y.y, o.z.y), Vec3::new(o.x.z, o.y.z, o.z.z));
    Affine3A::from_mat3_translation(matrix, Vec3::new(cframe.position.x, cframe.position.y, cframe.position.z))
}

pub fn from_affine(transform: &Affine3A) -> dom::CFrame {
    let m = transform.matrix3;
    let t = transform.translation;
    dom::CFrame::new(
        dom::Vector3::new(t.x, t.y, t.z),
        dom::Matrix3::new(
            dom::Vector3::new(m.x_axis.x, m.y_axis.x, m.z_axis.x),
            dom::Vector3::new(m.x_axis.y, m.y_axis.y, m.z_axis.y),
            dom::Vector3::new(m.x_axis.z, m.y_axis.z, m.z_axis.z),
        ),
    )
}

/// A stored CFrame property value as a transform (identity for nil or another type).
pub fn affine_of(value: Option<&Value>) -> Affine3A {
    match value {
        Some(Value::Dom(variant)) => match &**variant {
            Variant::CFrame(cframe) => to_affine(cframe),
            Variant::OptionalCFrame(Some(cframe)) => to_affine(cframe),
            _ => Affine3A::IDENTITY,
        },
        _ => Affine3A::IDENTITY,
    }
}

pub fn cframe_value(transform: &Affine3A) -> Value {
    Value::Dom(Rc::new(Variant::CFrame(from_affine(transform))))
}

/// A rotation (rows) as a client stores it in a part's CFrame: as written while every entry of RᵀR - I is within 1e-5 (a joint's
/// C0 / C1 within 5e-7: [`orthonormalized_within`], lua/instance.rs JOINT_TOLERANCE), else orthonormalized as `CFrame:Orthonormalize()` does it (lune_roblox's float32 Gram-Schmidt), and identity where
/// that is not a number (a zero column). Measured in a playing client (Studio 0.746, 2026-11-07): a column
/// stretched by 2e-6 or leaning 1e-5 toward another reads back as written, by 5e-6 or 2e-5 orthonormalized; a skewed
/// rotation reads back to the bit as Orthonormalize gives it, written to a part, through BulkMoveTo or as a Motor6D's C0; a
/// mirror stays one; a rotation with a zero column reads identity. (An Attachment's CFrame is stored otherwise:
/// [`attachment_stored`].)
pub fn stored_rotation(rows: [[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let normal = orthonormalized_within(rows, 1e-5);
    if normal.iter().flatten().all(|value| value.is_finite()) { normal } else { lune_roblox::datatypes::types::float32::IDENTITY }
}

/// A rotation as written while every entry of RᵀR - I is within `tolerance`, else as `CFrame:Orthonormalize()` makes it, not a
/// number and all: a joint's C0 / C1 keeps what a zero column or a column along another gives (lua/instance.rs stored_cframe),
/// where a part's CFrame takes the identity ([`stored_rotation`]).
pub fn orthonormalized_within(rows: [[f32; 3]; 3], tolerance: f32) -> [[f32; 3]; 3] {
    use lune_roblox::datatypes::types::float32;
    let column = |i: usize| [rows[0][i], rows[1][i], rows[2][i]];
    let (c0, c1, c2) = (column(0), column(1), column(2));
    let off = |a: [f32; 3], b: [f32; 3], want: f32| (float32::dot3(a, b) - want).abs() > tolerance;
    if !(off(c0, c0, 1.0) || off(c1, c1, 1.0) || off(c2, c2, 1.0) || off(c0, c1, 0.0) || off(c0, c2, 0.0) || off(c1, c2, 0.0)) {
        return rows;
    }
    float32::orthonormalize(&rows)
}

/// A transform's rotation as [`stored_rotation`] stores it
pub fn stored_transform(transform: &Affine3A) -> Affine3A {
    let m = transform.matrix3;
    let rows = [[m.x_axis.x, m.y_axis.x, m.z_axis.x], [m.x_axis.y, m.y_axis.y, m.z_axis.y], [m.x_axis.z, m.y_axis.z, m.z_axis.z]];
    let stored = stored_rotation(rows);
    if stored == rows {
        return *transform;
    }
    let matrix = Mat3::from_cols(
        Vec3::new(stored[0][0], stored[1][0], stored[2][0]),
        Vec3::new(stored[0][1], stored[1][1], stored[2][1]),
        Vec3::new(stored[0][2], stored[1][2], stored[2][2]),
    );
    Affine3A::from_mat3_translation(matrix, transform.translation.into())
}

pub fn vector_value(vector: Vec3) -> Value {
    Value::Vector3(dom::Vector3::new(vector.x, vector.y, vector.z))
}

pub fn vector_of(value: &Value) -> Option<Vec3> {
    match value {
        Value::Vector3(v) => Some(Vec3::new(v.x, v.y, v.z)),
        _ => None,
    }
}

/// A rotation's rows (glam is column-major)
fn rows_of(matrix: &Mat3) -> [[f32; 3]; 3] {
    let r = |row: usize, col: usize| matrix.col(col)[row];
    [[r(0, 0), r(0, 1), r(0, 2)], [r(1, 0), r(1, 1), r(1, 2)], [r(2, 0), r(2, 1), r(2, 2)]]
}

/// `CFrame:ToOrientation()` in degrees (Ry * Rx * Rz): the datatype's own decomposition (lune_roblox's float32::to_euler,
/// G3D's branches, locked when the middle term is within seven float steps of 1 or -1), each angle turned to degrees. A
/// client's Attachment.Orientation and its world forms read it so; a part's are [`part_degrees`] of it (measured on a 0.747
/// playing client and a server, two sessions: tools/parity/probes/euler_lock.luau).
pub fn orientation(matrix: &Mat3) -> Vec3 {
    let (x, y, z) = lune_roblox::datatypes::types::float32::to_euler("YXZ", &rows_of(matrix));
    Vec3::new(x.to_degrees(), y.to_degrees(), z.to_degrees())
}

/// A BasePart's Orientation and Rotation as a client reads them: each angle to the nearest thousandth of a degree, a half
/// rounded up (-0.0004 reads 0, -0.00051 reads -0.001; measured, tools/parity/probes/euler_lock.luau `read`); an
/// Attachment's are not rounded.
pub fn part_degrees(degrees: Vec3) -> Vec3 {
    let round = |angle: f32| (((angle as f64) * 1000.0 + 0.5).floor() / 1000.0) as f32;
    Vec3::new(round(degrees.x), round(degrees.y), round(degrees.z))
}

/// The rotation an Orientation write makes of degrees (Ry * Rx * Rz): [`from_degrees`] "YXZ".
pub fn from_orientation(degrees: Vec3) -> Mat3 {
    let (sx, cx, sy, cy, sz, cz) = sines(degrees);
    // (float32::from_euler("YXZ") written out: (Ry Rx) Rz with its sparse product's terms, in its order)
    let (a01, a02, a21, a22) = (sy * sx, sy * cx, cy * sx, cy * cx);
    mat3_of_rows([
        [cy * cz + a01 * sz, cy * -sz + a01 * cz, a02],
        [cx * sz, cx * cz, -sx],
        [-sy * cz + a21 * sz, -sy * -sz + a21 * cz, a22],
    ])
}

/// The sines and cosines of degrees times float32 pi over 180 (x, y, z): the radians an Orientation or Rotation write takes
fn sines(degrees: Vec3) -> (f32, f32, f32, f32, f32, f32) {
    let radians = |angle: f32| angle * std::f32::consts::PI / 180.0;
    let (x, y, z) = (radians(degrees.x), radians(degrees.y), radians(degrees.z));
    (x.sin(), x.cos(), y.sin(), y.cos(), z.sin(), z.cos())
}

/// The rotation a part's or an attachment's Orientation ("YXZ") or Rotation ("XYZ") write makes of its degrees: each angle times
/// float32 pi over 180, in that order, into the datatype's own Euler constructor (lune_roblox's float32::from_euler, which
/// CFrame.fromOrientation and CFrame.Angles call with the radians a script gives). Measured to the bit on a 0.747 playing client and
/// a server, two sessions each (2026-12-03, 200 writes of each from -400 to 400 degrees, the quarter turns and 89.99 / 90.01 among
/// them): `fromOrientation(math.rad(x), ...)` of the same degrees matches 52 of the 200 part writes, this 200 (glam's Mat3 products
/// of degrees times pi / 180 matched 44).
/// ([`from_orientation`] and [`from_rotation_xyz`] write the two orders out, operation for operation: lune's sparse product cost
/// a part's Orientation write 13 % more instructions; frame::tests::degrees_match_the_euler_constructor holds them to it.)
pub fn from_degrees(order: &str, degrees: Vec3) -> Mat3 {
    match order {
        "YXZ" => from_orientation(degrees),
        "XYZ" => from_rotation_xyz(degrees),
        _ => {
            let radians = |angle: f32| angle * std::f32::consts::PI / 180.0;
            mat3_of_rows(lune_roblox::datatypes::types::float32::from_euler(order, radians(degrees.x), radians(degrees.y), radians(degrees.z)))
        }
    }
}

/// A rotation of rows as glam's (column-major) matrix
fn mat3_of_rows(rows: [[f32; 3]; 3]) -> Mat3 {
    Mat3::from_cols(Vec3::new(rows[0][0], rows[1][0], rows[2][0]), Vec3::new(rows[0][1], rows[1][1], rows[2][1]), Vec3::new(rows[0][2], rows[1][2], rows[2][2]))
}

/// `CFrame:ToEulerAnglesXYZ()` in degrees (Rx * Ry * Rz), as [`orientation`] decomposes
pub fn rotation_xyz(matrix: &Mat3) -> Vec3 {
    let (x, y, z) = lune_roblox::datatypes::types::float32::to_euler("XYZ", &rows_of(matrix));
    Vec3::new(x.to_degrees(), y.to_degrees(), z.to_degrees())
}

/// The rotation a Rotation write makes of degrees (Rx * Ry * Rz): [`from_degrees`] "XYZ".
pub fn from_rotation_xyz(degrees: Vec3) -> Mat3 {
    let (sx, cx, sy, cy, sz, cz) = sines(degrees);
    // (float32::from_euler("XYZ") written out: (Rx Ry) Rz with its sparse product's terms, in its order)
    let (b10, b20) = (-sx * -sy, cx * -sy);
    mat3_of_rows([
        [cy * cz, cy * -sz, sy],
        [b10 * cz + cx * sz, b10 * -sz + cx * cz, -sx * cy],
        [b20 * cz + sx * sz, b20 * -sz + sx * cz, cx * cy],
    ])
}

/// `CFrame.fromMatrix(position, right, up)`: the back vector completes them, as Roblox does.
pub fn from_axes(position: Vec3, right: Vec3, up: Vec3) -> Affine3A {
    let right = right.normalize_or(Vec3::X);
    let back = right.cross(up).normalize_or(Vec3::Z);
    let up = back.cross(right);
    Affine3A::from_mat3_translation(Mat3::from_cols(right, up, back), position)
}

/// How short an Attachment's written axis may be, and the cross of its two axes, before the write is refused (studs)
const AXIS_MIN: f32 = 1e-4;

/// A vector times the inverse of its length, in float32; one that is not a number as it is
fn unit(v: Vec3) -> Vec3 {
    let length = v.dot(v);
    if length > 0.0 { v * (1.0 / length.sqrt()) } else { v }
}

/// An Attachment's unit vector: [`unit`] twice, the client's own way to one. Measured to the bit (a 0.747 playing client and a
/// server, two sessions each, 2026-12-03: 320 CFrame writes of turned frames with scaled and leaning columns, 200 Orientation and
/// 200 Rotation writes, 80 WorldCFrame writes): once matches 183 of the 320, three times 145 of the Orientation writes, twice every
/// one; (1, 1, 0) makes 0.70710683, where once makes 0.70710677.
fn unit_twice(v: Vec3) -> Vec3 {
    unit(unit(v))
}

/// The frame a client makes of a first axis `x` and a second `y` (unit already where it is): `y` less its part along `x`, made
/// unit ([`unit_twice`]), and Z = X x Y
fn axes_frame(x: Vec3, y: Vec3, position: Vec3) -> Affine3A {
    let along = x.dot(y);
    let y = unit_twice(y - along * x);
    Affine3A::from_mat3_translation(Mat3::from_cols(x, y, x.cross(y)), position)
}

/// An Attachment's frame with its Axis written, as a client writes it (a 0.747 playing client and a server, two sessions each
/// round: tools/parity/probes/attachment_axes.luau): an axis shorter than 1e-4 leaves the frame as it was (9.9e-5 does, 1.01e-4
/// does not; not-a-number is written), and so does one equal to the Axis it has (-0 for 0 too: the client keeps a value a write
/// equals, dom.rs exchange); else X is the axis made unit ([`unit_twice`]), the old SecondaryAxis less its part along X makes Y,
/// and Z = X x Y; where X x the old SecondaryAxis is shorter than 1e-4, Y is the old back vector x X instead, its zeros all +0
/// (measured: 1,024 written axes along the old SecondaryAxis, every sign of their zeros). The position stays.
pub fn with_axis(transform: &Affine3A, axis: Vec3) -> Affine3A {
    axis_taken(transform, axis).unwrap_or(*transform)
}

/// [`with_axis`]'s frame, None where the axis is refused or equals the one held
fn axis_taken(transform: &Affine3A, axis: Vec3) -> Option<Affine3A> {
    if axis.length() < AXIS_MIN || axis == Vec3::from(transform.matrix3.x_axis) {
        return None;
    }
    let x = unit_twice(axis);
    let old_y = Vec3::from(transform.matrix3.y_axis);
    let position = translation(transform);
    if x.cross(old_y).length() < AXIS_MIN {
        // (+ 0.0 makes a -0 +0 and leaves every other value as it is)
        let y = unit_twice(Vec3::from(transform.matrix3.z_axis).cross(x) + Vec3::ZERO);
        return Some(Affine3A::from_mat3_translation(Mat3::from_cols(x, y, x.cross(y)), position));
    }
    Some(axes_frame(x, old_y, position))
}

/// An Attachment's frame with its SecondaryAxis written (as [`with_axis`] was measured): X stays; while X x the axis is shorter
/// than 1e-4 (an axis that short, or that near X: the cross itself is measured, 3e-5 square to X is refused, 1e-4 taken, as is
/// 1e-4 off a unit axis along X), or the axis equals the SecondaryAxis it has, the frame stays as it was; else the axis less its
/// part along X makes Y and Z = X x Y.
pub fn with_secondary_axis(transform: &Affine3A, secondary: Vec3) -> Affine3A {
    secondary_checked(transform, secondary, Vec3::from(transform.matrix3.x_axis))
}

/// [`with_secondary_axis`] with the axis its refusal is checked against: X, or the Axis a CFrame write gave ([`attachment_stored`])
fn secondary_checked(transform: &Affine3A, secondary: Vec3, against: Vec3) -> Affine3A {
    if against.cross(secondary).length() < AXIS_MIN || secondary == Vec3::from(transform.matrix3.y_axis) {
        return *transform;
    }
    axes_frame(Vec3::from(transform.matrix3.x_axis), secondary, translation(transform))
}

/// What an Attachment (a Bone too) stores when `written` is written to its CFrame over `held`: the written position, then its X
/// column as an Axis write ([`with_axis`]) and its Y column as a SecondaryAxis write ([`with_secondary_axis`]), so the third
/// column is dropped, each refusal keeps that axis, and a frame of neither keeps the old rotation. Measured on a 0.747 playing
/// client and a server, two sessions each (2026-12-03): 320 turned frames with scaled and leaning columns, 3,072 signed
/// permutations with every sign of their zeros (fresh attachments, parented and not), zero, short, parallel, not-a-number and
/// infinite columns over a turned frame (the position always taken: a zero matrix leaves the old rotation at the new position),
/// all to the bit; its Orientation and Rotation writes store their rotation ([`from_degrees`]) the same way, and a WorldCFrame
/// write its parent's inverse times it ([`object_space`]). The SecondaryAxis's refusal is checked against the written X column made
/// unit without float32's range, when the Axis took it, else against the X kept: an X column 1e20 long makes X zero (its length
/// squared passes the range) and the Y column is still taken; a frame whose columns are 1e-3 or 1e-4 long is taken whole
/// (measured, both).
pub fn attachment_stored(held: &Affine3A, written: &Affine3A) -> Affine3A {
    let moved = with_translation(held, translation(written));
    let axis = Vec3::from(written.matrix3.x_axis);
    let (turned, against) = match axis_taken(&moved, axis) {
        Some(turned) => (turned, (axis.as_dvec3() / axis.as_dvec3().length()).as_vec3()),
        None => (moved, Vec3::from(moved.matrix3.x_axis)),
    };
    secondary_checked(&turned, Vec3::from(written.matrix3.y_axis), against)
}

/// `parent:VectorToObjectSpace(v)` in a client's float order: each column of the rotation dotted with `v`
pub fn vector_to_object(parent: &Affine3A, v: Vec3) -> Vec3 {
    let turned = lune_roblox::datatypes::types::float32::mat_t_vec(&rows_of(&parent.matrix3.into()), [v.x, v.y, v.z]);
    Vec3::new(turned[0], turned[1], turned[2])
}

/// `parent:Inverse() * world` in a client's float order (lune_roblox's CFrame: the inverse is the transposed rotation with the
/// position `-(Rᵀ p)`, a product takes each row dot a column left to right and adds the position last), which an attachment's
/// WorldCFrame write stores (measured, 80 writes through a turned part, 2026-12-03: glam's inverse matched none)
pub fn object_space(parent: &Affine3A, world: &Affine3A) -> Affine3A {
    use lune_roblox::datatypes::types::float32;
    let (p, r) = (translation(parent), rows_of(&parent.matrix3.into()));
    let t = float32::transpose(&r);
    let inverse_p = [0, 1, 2].map(|i| 0.0 - ((t[i][0] * p.x + t[i][1] * p.y) + t[i][2] * p.z));
    let (wp, wr) = (translation(world), rows_of(&world.matrix3.into()));
    let local_p = float32::mat_vec(&t, [wp.x, wp.y, wp.z]);
    let rotation = float32::mat_mul(&t, &wr);
    Affine3A::from_mat3_translation(mat3_of_rows(rotation), Vec3::new(local_p[0] + inverse_p[0], local_p[1] + inverse_p[1], local_p[2] + inverse_p[2]))
}

pub fn translation(transform: &Affine3A) -> Vec3 {
    Vec3::from(transform.translation)
}

pub fn with_translation(transform: &Affine3A, position: Vec3) -> Affine3A {
    Affine3A { matrix3: transform.matrix3, translation: Vec3A::from(position) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).abs().max_element() < 1e-3
    }

    #[test]
    fn euler_forms_round_trip() {
        // each form's middle angle within +-90 degrees, the others all round
        for degrees in [Vec3::new(10.0, 20.0, 30.0), Vec3::new(-45.0, 170.0, 5.0), Vec3::new(60.0, -120.0, 150.0)] {
            assert!(close(orientation(&from_orientation(degrees)), degrees), "{degrees}");
        }
        for degrees in [Vec3::new(10.0, 20.0, 30.0), Vec3::new(170.0, -45.0, 5.0), Vec3::new(-120.0, 60.0, 150.0)] {
            assert!(close(rotation_xyz(&from_rotation_xyz(degrees)), degrees), "{degrees}");
        }
        // gimbal lock: the last angle reads 0, the rotation is the same
        for degrees in [Vec3::new(30.0, 90.0, 0.0), Vec3::new(0.0, -90.0, 0.0)] {
            assert!(close(rotation_xyz(&from_rotation_xyz(degrees)), degrees), "{degrees}");
        }
        assert!(close(orientation(&from_orientation(Vec3::new(90.0, 40.0, 0.0))), Vec3::new(90.0, 40.0, 0.0)));
        // CFrame.Angles(0, math.rad(90), 0) turns -Z (the look vector) to -X
        let turned = from_rotation_xyz(Vec3::new(0.0, 90.0, 0.0)) * Vec3::NEG_Z;
        assert!(close(turned, Vec3::NEG_X), "{turned}");
    }

    /// The written-out Orientation and Rotation products give lune's Euler constructor's bits (the client's), signed zeros and
    /// infinities included; any not-a-number for one (which NaN a product of two gives is the compiler's choice of operand order,
    /// and a client's is not measured)
    #[test]
    fn degrees_match_the_euler_constructor() {
        use lune_roblox::datatypes::types::float32;
        let radians = |angle: f32| angle * std::f32::consts::PI / 180.0;
        let mut values = vec![0.0f32, -0.0, 90.0, -90.0, 180.0, -180.0, 45.0, 89.99, 90.01, 360.0, 720.0, 1e-5, -1e-5, 1e30, f32::INFINITY, f32::NAN];
        let mut seed = 0x9E37_79B9u32;
        for _ in 0..3000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            values.push((seed % 800_000) as f32 / 1000.0 - 400.0);
        }
        let bits = |m: Mat3| m.to_cols_array().map(|value| if value.is_nan() { f32::NAN.to_bits() } else { value.to_bits() });
        for (i, &x) in values.iter().enumerate() {
            let (y, z) = (values[(i * 7 + 3) % values.len()], values[(i * 13 + 5) % values.len()]);
            let d = Vec3::new(x, y, z);
            for (order, ours) in [("YXZ", from_orientation(d)), ("XYZ", from_rotation_xyz(d))] {
                let theirs = mat3_of_rows(float32::from_euler(order, radians(x), radians(y), radians(z)));
                assert_eq!(bits(ours), bits(theirs), "{order} {d}");
            }
        }
    }

    #[test]
    fn dom_cframes_keep_rows() {
        let transform = Affine3A::from_mat3_translation(from_orientation(Vec3::new(10.0, 40.0, -20.0)), Vec3::new(1.0, 2.0, 3.0));
        let back = to_affine(&from_affine(&transform));
        assert!(back.abs_diff_eq(transform, 1e-6));
        // rbx-dom rows: R00 R01 R02 is the first row
        let cframe = from_affine(&Affine3A::from_mat3(Mat3::from_rotation_z(std::f32::consts::FRAC_PI_2)));
        assert!((cframe.orientation.x.y - -1.0).abs() < 1e-6, "{:?}", cframe.orientation);
    }
}
