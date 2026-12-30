#!/usr/bin/env python3
"""LibreModeler Blender bridge — protocol version 1.

Reviewed application code (DESIGN.md 13.2): this script ships inside the
LibreModeler binary (embedded at build time from this repository path) and
is executed as ``blender --background --python <this script>``. It never
executes untrusted code: the request payload is data only, and the only
operations are the fixed handlers below. There is no network access.

Invocation (controlled by the Rust launcher in
``crates/backends/src/blender.rs``)::

    blender --background --disable-autoexec --factory-startup \
        --python-exit-code 1 --python lm_bridge.py -- <request.json> <response.json>

``sys.argv`` inside Blender is the full command line, so this script takes
the arguments following the last ``--`` (empirically confirmed on Blender
5.3.0; see assignments/LM-006).

Protocol v1 — request (written by the launcher)::

    {"protocol_version": 1, "request_id": "<id>",
     "operation": "mesh.create_cylinder",
     "payload": {"scene_path": "/abs/path/scene.blend",
                 "radius_m": 0.5, "height_m": 2.0, "segments": 32,
                 "object_id": "cyl-1"}}

Protocol v1 — response (the structured result channel; Blender's own
stdout/stderr are diagnostics and are never protocol data)::

    {"protocol_version": 1, "request_id": "<id>", "status": "ok",
     "result": {"blender_version": "5.3.0", "blender_version_tuple": [5, 3, 0],
                "python_version": "3.11.0", "capabilities": [...]}}

or, on failure::

    {"protocol_version": 1, "request_id": "<id>", "status": "error",
     "error": {"category": "invalid_input", "detail": "..."}}

Operations (LM-007, LM-008, LM-009, LM-016, LM-019, LM-020; DESIGN.md 6.3, 7.2, 9.1). Every scene operation takes a
``scene_path`` payload field: an absolute path to the staged native
``.blend`` file. The job loads that file when it exists and otherwise
starts from a cleared (empty) scene; a successful mutation is saved back
to ``scene_path`` (the accepted revision), while a rejected request never
touches the file because all validation runs before any mutation. Object
identity is the ``lm_object_id`` custom property (stable across save and
reopen); display names are informational only. Units are meters and
radians throughout, in Blender's native right-handed Z-up frame, which
matches the LibreModeler canonical frame (no axis conversion).

Exit codes: 0 when a response was written successfully (including a
structured ``error`` response the launcher will read), 1 for handled
failures, 2 for usage errors (bad argv). An uncaught exception would exit
0 by default in Blender, which is why the launcher always passes
``--python-exit-code 1``.
"""

import hashlib
import json
import math
import os
import struct
import sys
import tempfile
import unicodedata

PROTOCOL_VERSION = 1
SUPPORTED_OPERATIONS = (
    "health",
    "scene.describe",
    "mesh.create_cylinder",
    "mesh.create_cube",
    "mesh.create_sphere",
    "mesh.create_fixture",
    "mesh.inspect",
    "object.transform",
    "object.set_parent",
    "object.join",
    "mesh.boolean_union",
    "mesh.boolean_difference",
    "mesh.boolean_intersect",
    "mesh.bevel",
    "mesh.array",
    "object.apply_modifiers",
    "view.render",
    "material.assign",
    "mesh.uv_unwrap",
    "mesh.uv_validate",
    "asset.export",
    "asset.reimport",
)
# The documented initial UV method (LM-020; DESIGN.md 9.1 "validate
# material assignments and UV availability"; normative docs: docs/uv.md).
#
# ``bpy.ops.uv.smart_project`` with these fixed parameters was verified
# against real Blender 5.3.0 in headless mode: it is deterministic across
# processes (identical SHA-256 of the full loop-coordinate set for two
# separate Blender runs), produces coordinates inside [0, 1], packs faces
# into non-overlapping islands on simple fixtures, and *creates* the UV
# layer that UV-less fixtures (``open_plane``) need. The parameters are
# part of the operation contract — not per-call knobs — so repeated
# unwraps of the same geometry reproduce exactly.
#
# ``bpy.ops.uv.cube_project`` was probed and rejected: in Blender 5.3 it
# maps every face to the full unit square (all face pairs fully overlap),
# which would contradict the overlap validation below.
UV_ANGLE_LIMIT = 1.15253  # smart-project angle limit (~66 degrees, default)
UV_ISLAND_MARGIN = 0.02  # margin between packed UV islands
# Validation tolerances (docs/uv.md): coordinates outside [0, 1] beyond
# this epsilon count as out of range; face UV bounding boxes whose
# intersection exceeds this epsilon in *both* axes count as overlapping
# (a conservative approximation: it can report overlap for faces whose
# triangles do not actually overlap, never the reverse).
UV_RANGE_EPSILON = 1e-9
UV_OVERLAP_EPSILON = 1e-9
# Overlap examples are capped so a pathological mesh cannot flood the
# protocol; the total pair count is always reported.
UV_OVERLAP_EXAMPLE_LIMIT = 16
# Deterministic test-fixture generators (LM-008 acceptance criteria:
# "known closed, open and invalid mesh fixtures"). The closed fixture is
# the existing mesh.create_cube primitive; these two cover the open and
# invalid classes. They are fixture generators, not modeling operations.
FIXTURE_KINDS = ("open_plane", "nonfinite_cube")
# Deterministic inspection views (LM-009; DESIGN.md 6.3). The tokens are
# exactly the seven core RenderView variants — a superset of the
# assignment's front/side/top/perspective. VIEW_TABLE maps each view to
# its camera Euler (XYZ, radians) and, for the orthographic views, the two
# world axes spanning the image plane (horizontal u, vertical v). Blender
# cameras look down their local -Z axis; the table was verified against
# real Blender 5.3.0 (assignments/LM-009 probe).
RENDER_VIEWS = ("front", "back", "left", "right", "top", "bottom", "perspective")
VIEW_TABLE = {
    "front": ((math.pi / 2, 0.0, 0.0), (0, 2)),
    "back": ((math.pi / 2, 0.0, math.pi), (0, 2)),
    "right": ((math.pi / 2, 0.0, math.pi / 2), (1, 2)),
    "left": ((math.pi / 2, 0.0, -math.pi / 2), (1, 2)),
    "top": ((0.0, 0.0, 0.0), (0, 1)),
    "bottom": ((math.pi, 0.0, 0.0), (0, 1)),
    # Perspective: azimuth 45 degrees, elevation 30 degrees (front-right).
    "perspective": ((math.radians(60.0), 0.0, math.radians(45.0)), None),
}
RENDER_DEVICES = ("cpu", "gpu")
# Fixed modest sample count: the 4096 factory default is far too slow for
# headless inspection renders. With a fixed seed and denoising off,
# identical renders are byte-identical apart from Blender's volatile
# timing tEXt chunks (probe-verified; the Rust layer strips those).
RENDER_SAMPLES = 64
# Framing margin: the object's silhouette/bounding sphere spans at most
# 1/FRAMING_MARGIN of the frame in every view.
FRAMING_MARGIN = 1.25
# Upper bound on render dimensions (mirrored by the Rust-side validation).
MAX_DIMENSION_PX = 16384
# Fixed sun lighting (probe-verified: object visible and correctly shaded;
# fixed energy/orientation keeps renders reproducible).
SUN_ENERGY = 3.0
SUN_ROTATION_RADIANS = (math.radians(50.0), 0.0, math.radians(30.0))
# Perspective projection constants (Blender defaults; recorded in metadata).
PERSPECTIVE_LENS_MM = 50.0
MAX_DETAIL_LEN = 2000
# Mirrors libremodeler_core::id::MAX_ID_LEN (token rules are validated
# again here because the bridge is the operation authority).
MAX_ID_LEN = 128
OBJECT_ID_PROPERTY = "lm_object_id"
# Stable id property on material datablocks (LM-019): the bridge tracks
# materials by this custom property, exactly like objects use
# ``lm_object_id``. Reassigning the same material id updates the existing
# datablock, so material revisions evolve in place inside the native file.
MATERIAL_ID_PROPERTY = "lm_material_id"
# Maps the intent wire color-space tokens (core ``ColorSpace::wire``) to
# Blender image color-space names (probe-verified on Blender 5.3.0: both
# 'sRGB' and 'Non-Color' are available). The intent layer requires an
# explicit color space per image; this table realizes it verbatim — no
# implicit default exists on either side.
COLOR_SPACES = {"srgb": "sRGB", "non_color": "Non-Color"}
# Asset delivery (LM-021; DESIGN.md 8.1 "exporting supported formats
# with conversion warnings", docs/export.md).
#
# ``TESTED_EXPORT_FORMATS`` is the advertise-when-tested set: a format
# is accepted only after it has passed the full export → isolated
# re-import fidelity evaluation on real Blender (the acceptance suite
# ``crates/backends/tests/export_real.rs``) and is documented in
# docs/export.md. FBX/STL/STEP are deliberately absent (LM-021 scope
# boundary: they require separate capability/fidelity evaluation);
# requesting one is a structured capability gap, never a silent success
# or an untested write.
TESTED_EXPORT_FORMATS = ("glb",)
# Artifact extension per tested format (the bridge enforces it on both
# the export target and the re-import source).
EXPORT_FORMAT_EXTENSIONS = {"glb": ".glb"}
# Explicit glTF exporter settings (LM-021 design: the export contract
# passes every relevant parameter explicitly instead of relying on the
# operator's defaults, so the artifact content is reproducible across
# Blender builds). Settings whose RNA property the running build does
# not expose are skipped — there is no default to rely on then; the
# REQUIRED settings must exist or the build reports a structured
# capability gap. Probe-verified against real Blender 5.3.0.
GLTF_EXPORT_SETTINGS = {
    "export_format": "GLB",
    # The modifier stack is applied (history does not survive; recorded
    # as a known geometry loss in the delivery report).
    "export_apply": True,
    # glTF is Y-up right-handed: Blender Z-up → artifact Y-up (the
    # exporter/importer convert transparently; recorded in the report).
    "export_yup": True,
    "export_texcoords": True,
    "export_normals": True,
    "export_tangents": False,
    "export_materials": "EXPORT",
    # AUTO keeps the source image encoding (PNG in → PNG in the GLB).
    "export_image_format": "AUTO",
    "export_cameras": False,
    "export_lights": False,
    "export_animations": False,
    "export_skins": False,
    "export_morph": False,
    "export_morph_normal": False,
    "export_morph_tangent": False,
    # Internal tracking properties (lm_object_id / lm_material_id) stay
    # out of deliverables.
    "export_extras": False,
    "export_attributes": False,
    "export_gpu_instances": False,
    "export_draco_mesh_compression_enable": False,
    "export_meshopt_compression_enable": False,
    "export_image_add_compressed_images": False,
    # The bridge enforces its own new-path/overwrite target policy
    # (DESIGN.md 11.2); Blender's silent overwrite must never fire.
    "check_existing": False,
}
REQUIRED_GLTFS_SETTINGS = (
    "export_format",
    "export_apply",
    "export_yup",
    "export_texcoords",
    "export_normals",
    "export_materials",
    "check_existing",
)
# glTF container magic numbers (GLB header + first chunk).
GLB_MAGIC = 0x46546C67  # 'glTF'
GLB_JSON_CHUNK_TYPE = 0x4E4F534A  # 'JSON'


class InvalidInputError(ValueError):
    """Payload/semantic validation failure (reported as ``invalid_input``).

    Anything raised from a handler that is *not* one of the classes below
    is treated as a backend failure: the request was well-formed but the
    operation could not run.
    """


class NumericalFailureError(RuntimeError):
    """Difficult-input geometry failure (reported as ``numerical_failure``).

    Raised when an operation ran to completion but produced degenerate or
    non-finite geometry (an empty union result, non-finite vertex
    coordinates, or a modifier-apply exception). The detail carries the
    numerical diagnostics (LM-016); the accepted revision is never saved.
    """


class CapabilityGapError(RuntimeError):
    """Requested feature unavailable in this Blender build (``capability_gap``).

    Raised when the request is well-formed but the running Blender lacks
    the capability it needs (for example a boolean solver missing from the
    modifier RNA). The launcher maps this to a missing-capability error.
    """


def write_response(path, payload):
    """Writes one response document atomically (temp file + rename)."""
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as handle:
        json.dump(payload, handle, ensure_ascii=False)
        handle.write("\n")
    os.replace(tmp, path)


def error_response(request_id, category, detail):
    return {
        "protocol_version": PROTOCOL_VERSION,
        "request_id": request_id,
        "status": "error",
        "error": {"category": category, "detail": str(detail)[:MAX_DETAIL_LEN]},
    }


# ---------------------------------------------------------------------------
# Payload validation (runs before any scene mutation)
# ---------------------------------------------------------------------------


def require_payload(payload):
    if not isinstance(payload, dict):
        raise InvalidInputError("payload is required and must be a JSON object")
    return payload


def require_str(payload, key):
    value = payload.get(key)
    if not isinstance(value, str) or not value:
        raise InvalidInputError("%s must be a non-empty string" % key)
    return value


def validate_object_token(value, key):
    """Validates one object id token (mirrors the core id token rules)."""
    if len(value) > MAX_ID_LEN:
        raise InvalidInputError(
            "%s '%s' must be at most %d characters" % (key, value, MAX_ID_LEN)
        )
    if any(c.isspace() or unicodedata.category(c) == "Cc" for c in value):
        raise InvalidInputError(
            "%s '%s' must not contain whitespace or control characters" % (key, value)
        )
    return value


def require_object_id(payload, key):
    return validate_object_token(require_str(payload, key), key)


def require_scene_path(payload):
    """Returns the absolute, normalized staged scene file path."""
    value = require_str(payload, "scene_path")
    if not os.path.isabs(value):
        raise InvalidInputError(
            "scene_path must be an absolute path, got %r" % (value,)
        )
    return os.path.abspath(value)


def require_finite_number(payload, key, minimum=None, exclusive=False):
    value = payload.get(key)
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise InvalidInputError("%s must be a number" % key)
    value = float(value)
    if not math.isfinite(value):
        raise InvalidInputError("%s must be a finite number" % key)
    if minimum is not None:
        if exclusive and value <= minimum:
            raise InvalidInputError(
                "%s must be greater than %s" % (key, minimum)
            )
        if not exclusive and value < minimum:
            raise InvalidInputError("%s must be at least %s" % (key, minimum))
    return value


def require_int(payload, key, minimum, maximum=None):
    value = payload.get(key)
    if isinstance(value, bool) or not isinstance(value, int):
        raise InvalidInputError("%s must be an integer" % key)
    if value < minimum or (maximum is not None and value > maximum):
        raise InvalidInputError("%s must be between %d and %d" % (key, minimum, maximum))
    return value


def require_vector(payload, key, length=3):
    value = payload.get(key)
    if not isinstance(value, list) or len(value) != length:
        raise InvalidInputError("%s must be a list of %d numbers" % (key, length))
    result = []
    for index, item in enumerate(value):
        if isinstance(item, bool) or not isinstance(item, (int, float)):
            raise InvalidInputError("%s[%d] must be a number" % (key, index))
        item = float(item)
        if not math.isfinite(item):
            raise InvalidInputError("%s[%d] must be a finite number" % (key, index))
        result.append(item)
    return result


def reject_unknown_keys(payload, known):
    """Rejects unknown payload fields per the versioned schema.

    DESIGN.md 7.2: "Reject unknown fields or operations according to the
    versioned schema." The versioned schema is
    ``schemas/blender-bridge-v1.schema.json``; its per-operation payload
    definitions use ``additionalProperties: false`` to match this check.
    """
    unknown = sorted(set(payload) - set(known))
    if unknown:
        raise InvalidInputError(
            "unknown payload field(s): %s" % ", ".join(unknown)
        )


# ---------------------------------------------------------------------------
# Scene handling (staged native files; DESIGN.md 7.3)
# ---------------------------------------------------------------------------


def load_scene(scene_path):
    """Loads the staged scene, or clears to a deterministic empty scene.

    Opening a file never modifies it; only :func:`save_scene` writes.
    Returns ``True`` when an existing file was opened, ``False`` when the
    job started from an empty scene.
    """
    import bpy

    if os.path.isfile(scene_path):
        try:
            bpy.ops.wm.open_mainfile(filepath=scene_path)
        except Exception as err:
            raise InvalidInputError(
                "scene file could not be opened: %s: %s" % (scene_path, err)
            )
        return True
    for obj in list(bpy.data.objects):
        bpy.data.objects.remove(obj, do_unlink=True)
    return False


def save_scene(scene_path):
    """Saves the current scene as the accepted revision at `scene_path`."""
    import bpy

    bpy.ops.wm.save_as_mainfile(filepath=scene_path)


def find_object_by_id(object_id):
    """Returns the tracked object with this stable id, or ``None``."""
    import bpy

    for obj in bpy.data.objects:
        if tracked_id(obj) == object_id:
            return obj
    return None


def tracked_id(obj):
    """The stable ``lm_object_id`` of `obj`, normalized to a string."""
    value = obj.get(OBJECT_ID_PROPERTY)
    if value is None:
        return None
    return value if isinstance(value, str) else str(value)


def require_object(payload, key):
    """Resolves and returns the object named by `payload[key]`.

    # Errors

    `InvalidInputError` naming the affected id when the field is not a
    valid token or no object with that id exists in the loaded scene.
    """
    object_id = require_object_id(payload, key)
    obj = find_object_by_id(object_id)
    if obj is None:
        raise InvalidInputError("%s: object '%s' not found in scene" % (key, object_id))
    return obj


def _clean(value):
    """float(v) normalized so -0.0 prints as 0.0."""
    return float(value) + 0.0


def object_record(obj):
    """One entry of a `scene.describe` result for `obj`."""
    location, rotation, scale = obj.matrix_world.decompose()
    euler = rotation.to_euler("XYZ")
    return {
        "object_id": tracked_id(obj),
        "name": obj.name,
        "type": obj.type,
        "parent_id": tracked_id(obj.parent) if obj.parent else None,
        "dimensions_m": [_clean(dim) for dim in obj.dimensions],
        "transform": {
            "translation_m": [_clean(value) for value in location],
            "rotation_radians": [_clean(value) for value in euler],
            "scale": _clean(scale[0]),
        },
        "vertex_count": int(len(obj.data.vertices)) if obj.type == "MESH" else 0,
        # UV layer assignment tracking (LM-020; DESIGN.md 10.1 scene
        # evidence): the names of every UV layer on the mesh, sorted;
        # empty for non-mesh objects and for meshes without UV layers.
        "uv_layers": (
            sorted(layer.name for layer in obj.data.uv_layers)
            if obj.type == "MESH"
            else []
        ),
    }


# ---------------------------------------------------------------------------
# Operation handlers
# ---------------------------------------------------------------------------


def health():
    """Reports the running Blender's version and this bridge's capabilities.

    Exercises real bpy state (DESIGN.md 8.2: bridge tests must exercise
    actual Blender, not a simulation).
    """
    import bpy  # provided by the Blender runtime

    major, minor, patch = (int(part) for part in bpy.app.version[:3])
    return {
        "blender_version": bpy.app.version_string,
        "blender_version_tuple": [major, minor, patch],
        "python_version": sys.version.split()[0],
        "capabilities": list(SUPPORTED_OPERATIONS),
    }


def handle_scene_describe(payload):
    require_payload(payload)
    reject_unknown_keys(payload, ("scene_path",))
    scene_path = require_scene_path(payload)
    import bpy

    scene_loaded = load_scene(scene_path)
    objects = [object_record(obj) for obj in sorted(bpy.data.objects, key=lambda o: o.name)]
    return {
        "operation": "scene.describe",
        "scene_path": scene_path,
        "scene_loaded": scene_loaded,
        "object_count": len(objects),
        "objects": objects,
        # Read-only: the accepted revision is never written by describe.
        "saved": False,
    }


def handle_mesh_create(payload, operation):
    require_payload(payload)
    scene_path = require_scene_path(payload)
    object_id = require_object_id(payload, "object_id")

    # All numeric validation happens before the scene is loaded or touched.
    if operation == "mesh.create_cylinder":
        reject_unknown_keys(
            payload, ("scene_path", "object_id", "radius_m", "height_m", "segments")
        )
        radius_m = require_finite_number(payload, "radius_m", minimum=0.0, exclusive=True)
        height_m = require_finite_number(payload, "height_m", minimum=0.0, exclusive=True)
        segments = require_int(payload, "segments", minimum=3)
    elif operation == "mesh.create_cube":
        reject_unknown_keys(payload, ("scene_path", "object_id", "size_m"))
        size_m = require_finite_number(payload, "size_m", minimum=0.0, exclusive=True)
    else:  # mesh.create_sphere
        reject_unknown_keys(
            payload, ("scene_path", "object_id", "radius_m", "segments", "rings")
        )
        radius_m = require_finite_number(payload, "radius_m", minimum=0.0, exclusive=True)
        segments = require_int(payload, "segments", minimum=3)
        rings = require_int(payload, "rings", minimum=2)

    load_scene(scene_path)
    if find_object_by_id(object_id) is not None:
        raise InvalidInputError(
            "object_id '%s' already exists in scene; object ids must be unique"
            % object_id
        )

    import bpy

    if operation == "mesh.create_cylinder":
        bpy.ops.mesh.primitive_cylinder_add(
            vertices=segments, radius=radius_m, depth=height_m,
            location=(0.0, 0.0, 0.0),
        )
    elif operation == "mesh.create_cube":
        bpy.ops.mesh.primitive_cube_add(size=size_m, location=(0.0, 0.0, 0.0))
    else:
        bpy.ops.mesh.primitive_uv_sphere_add(
            segments=segments, ring_count=rings, radius=radius_m,
            location=(0.0, 0.0, 0.0),
        )

    obj = bpy.context.active_object
    if obj is None or obj.type != "MESH":
        # Well-formed request, but the runtime did not cooperate.
        raise RuntimeError("primitive operator did not produce a mesh object")
    obj.name = object_id
    obj[OBJECT_ID_PROPERTY] = object_id
    bpy.context.view_layer.update()

    save_scene(scene_path)
    return {
        "operation": operation,
        "object_id": object_id,
        "name": obj.name,
        "dimensions_m": [_clean(dim) for dim in obj.dimensions],
        "vertex_count": int(len(obj.data.vertices)),
        "scene_path": scene_path,
        "saved": True,
    }


def measure_mesh(obj):
    """Measures one mesh object (LM-008; DESIGN.md 10.1 geometry evidence).

    ``nonfinite_coordinate_count`` counts non-finite components of the
    *stored* (object-space) vertex coordinates — the mesh data itself.
    World-space bounds are computed from ``matrix_world @ v.co`` (meters)
    and are reported only when the mesh has vertices, every stored
    coordinate is finite, and the world transform yields finite positions
    (a NaN coordinate multiplied by a zero matrix entry poisons the whole
    world position under IEEE 754, so the world domain would overcount;
    a non-finite transform instead yields null bounds with a zero count,
    which the core flags as inconsistent and marks inconclusive). JSON
    cannot carry NaN, so ``null`` bounds keep the invalid fixture
    representable — the measurement documents itself via the count.

    Edge classification uses bmesh in object space (topology is
    transform-independent): a boundary edge has one incident face, a
    non-manifold edge more than two, a loose edge none. Connected
    components are found by union-find over edges.
    """
    import bmesh
    import math

    mesh = obj.data
    object_coords = [tuple(vertex.co) for vertex in mesh.vertices]
    nonfinite = sum(
        1
        for coordinate in object_coords
        for component in coordinate
        if not math.isfinite(component)
    )
    bounds_min = None
    bounds_max = None
    if object_coords and nonfinite == 0:
        world = [obj.matrix_world @ vertex.co for vertex in mesh.vertices]
        if all(math.isfinite(component) for position in world for component in position):
            bounds_min = [
                _clean(min(position[axis] for position in world)) for axis in range(3)
            ]
            bounds_max = [
                _clean(max(position[axis] for position in world)) for axis in range(3)
            ]

    bm = bmesh.new()
    try:
        bm.from_mesh(mesh)
        bm.verts.ensure_lookup_table()
        bm.edges.ensure_lookup_table()
        bm.faces.ensure_lookup_table()
        boundary_edges = sum(1 for edge in bm.edges if len(edge.link_faces) == 1)
        nonmanifold_edges = sum(1 for edge in bm.edges if len(edge.link_faces) > 2)
        loose_edges = sum(1 for edge in bm.edges if len(edge.link_faces) == 0)
        loose_vertices = sum(1 for vertex in bm.verts if len(vertex.link_edges) == 0)
        parent = list(range(len(bm.verts)))

        def find(index):
            while parent[index] != index:
                parent[index] = parent[parent[index]]
                index = parent[index]
            return index

        for edge in bm.edges:
            root_a = find(edge.verts[0].index)
            root_b = find(edge.verts[1].index)
            if root_a != root_b:
                parent[root_a] = root_b
        components = len({find(vertex.index) for vertex in bm.verts})
    finally:
        bm.free()

    return {
        "bounds_min_m": bounds_min,
        "bounds_max_m": bounds_max,
        "vertex_count": len(mesh.vertices),
        "edge_count": len(mesh.edges),
        "face_count": len(mesh.polygons),
        "nonfinite_coordinate_count": nonfinite,
        "boundary_edge_count": boundary_edges,
        "nonmanifold_edge_count": nonmanifold_edges,
        "loose_edge_count": loose_edges,
        "loose_vertex_count": loose_vertices,
        "connected_component_count": components,
    }


def handle_mesh_inspect(payload):
    """Measures one tracked mesh object; read-only, never saves.

    The accepted revision is untouched by inspection: only mutating
    operations save (DESIGN.md 7.3 staged revisions).
    """
    require_payload(payload)
    reject_unknown_keys(payload, ("scene_path", "object_id"))
    scene_path = require_scene_path(payload)
    object_id = require_object_id(payload, "object_id")

    scene_loaded = load_scene(scene_path)
    obj = require_object(payload, "object_id")
    if obj.type != "MESH":
        raise InvalidInputError(
            "object_id: object '%s' is not a mesh (type %s)" % (object_id, obj.type)
        )
    return {
        "operation": "mesh.inspect",
        "scene_path": scene_path,
        "scene_loaded": scene_loaded,
        "object_id": object_id,
        "measurements": measure_mesh(obj),
        # Read-only: the accepted revision is never written by inspect.
        "saved": False,
    }


def handle_mesh_create_fixture(payload):
    """Creates one deterministic test-fixture object and saves.

    Fixture kinds (LM-008 acceptance criteria):

    - ``open_plane``: a single quad — an open surface with four boundary
      edges (the known open fixture);
    - ``nonfinite_cube``: a cube with one NaN vertex coordinate — the
      known invalid fixture (exercises the finite-coordinates check and
      the promotion gate end-to-end).

    The result carries no ``dimensions_m``: a fixture's dimensions are
    only meaningful once measured by ``mesh.inspect`` (a NaN coordinate
    makes Blender's own bounding box undefined), so measurements come
    from the inspect operation instead.
    """
    require_payload(payload)
    reject_unknown_keys(
        payload, ("scene_path", "object_id", "kind", "size_m")
    )
    scene_path = require_scene_path(payload)
    object_id = require_object_id(payload, "object_id")
    kind = require_str(payload, "kind")
    if kind not in FIXTURE_KINDS:
        raise InvalidInputError(
            "kind must be one of %s, got %r" % (", ".join(FIXTURE_KINDS), kind)
        )
    size_m = require_finite_number(payload, "size_m", minimum=0.0, exclusive=True)

    load_scene(scene_path)
    if find_object_by_id(object_id) is not None:
        raise InvalidInputError(
            "object_id '%s' already exists in scene; object ids must be unique"
            % object_id
        )

    import bpy

    if kind == "open_plane":
        # A single quad: 4 vertices, 4 edges, 1 face, 4 boundary edges.
        half = size_m / 2.0
        mesh = bpy.data.meshes.new(object_id)
        mesh.from_pydata(
            [
                (-half, -half, 0.0),
                (half, -half, 0.0),
                (half, half, 0.0),
                (-half, half, 0.0),
            ],
            [],
            [(0, 1, 2, 3)],
        )
        obj = bpy.data.objects.new(object_id, mesh)
        bpy.context.scene.collection.objects.link(obj)
    else:  # nonfinite_cube
        bpy.ops.mesh.primitive_cube_add(size=size_m, location=(0.0, 0.0, 0.0))
        obj = bpy.context.active_object
        if obj is None or obj.type != "MESH":
            raise RuntimeError("cube primitive operator did not produce a mesh object")
        vertex = obj.data.vertices[0]
        obj.data.vertices[0].co = (float("nan"), vertex.co[1], vertex.co[2])

    obj.name = object_id
    obj[OBJECT_ID_PROPERTY] = object_id
    bpy.context.view_layer.update()

    save_scene(scene_path)
    return {
        "operation": "mesh.create_fixture",
        "object_id": object_id,
        "name": obj.name,
        "kind": kind,
        "vertex_count": int(len(obj.data.vertices)),
        "scene_path": scene_path,
        "saved": True,
    }


# ---------------------------------------------------------------------------
# View rendering (LM-009; DESIGN.md 6.3 visual inspection)
# ---------------------------------------------------------------------------


def _view_direction(euler):
    """Unit vector the camera looks along for an XYZ Euler with ry = 0.

    Blender cameras look down their local -Z axis, so the world-space look
    direction is ``Rz(rz) @ Rx(rx) @ (0, 0, -1)``::

        (-sin(rx) sin(rz), sin(rx) cos(rz), -cos(rx))

    All table entries have ry = 0, so this closed form is exact.
    """
    rx, _, rz = euler
    return (
        -math.sin(rx) * math.sin(rz),
        math.sin(rx) * math.cos(rz),
        -math.cos(rx),
    )


def world_geometry_bounds():
    """World-space AABB of all finite mesh vertices in the loaded scene.

    Reuses the ``measure_mesh`` finiteness discipline (LM-008): only world
    positions built from finite stored coordinates count, so NaN geometry
    can never poison the framing box. Returns ``(bounds_min, bounds_max)``
    (meters) or raises ``InvalidInputError`` when the scene has no mesh
    geometry or no finite world-space positions.
    """
    import bpy

    meshes = [obj for obj in bpy.data.objects if obj.type == "MESH"]
    if not meshes:
        raise InvalidInputError(
            "scene contains no mesh geometry; stage renderable geometry first"
        )
    positions = []
    for obj in meshes:
        for vertex in obj.data.vertices:
            position = obj.matrix_world @ vertex.co
            if all(math.isfinite(component) for component in position):
                positions.append(position)
    if not positions:
        raise InvalidInputError(
            "scene geometry has no finite world-space positions; cannot "
            "frame a view"
        )
    bounds_min = [
        min(position[axis] for position in positions) for axis in range(3)
    ]
    bounds_max = [
        max(position[axis] for position in positions) for axis in range(3)
    ]
    return bounds_min, bounds_max


def handle_view_render(payload):
    """Renders one inspection view; read-only w.r.t. the scene file.

    LM-009 (DESIGN.md 6.3): deterministic orthographic and perspective
    views with recorded camera pose, projection, framing, lighting, render
    settings and resolution. The scene file is never saved — inspection
    does not mutate the accepted revision. The camera and sun light are
    ephemeral: created in memory for this job and removed before the
    result is returned. The raw PNG is written to ``output_path``; the
    Rust layer verifies it (existence, PNG validity, IHDR dimensions),
    strips Blender's volatile timing chunks and hashes it, so a missing or
    corrupt render can never be reported as a successful inspection.
    """
    require_payload(payload)
    reject_unknown_keys(
        payload,
        ("scene_path", "view", "output_path", "width_px", "height_px", "device"),
    )
    scene_path = require_scene_path(payload)
    view = require_str(payload, "view")
    if view not in RENDER_VIEWS:
        raise InvalidInputError(
            "view must be one of %s; got %r" % (", ".join(RENDER_VIEWS), view)
        )
    output_path = require_str(payload, "output_path")
    if not os.path.isabs(output_path):
        raise InvalidInputError(
            "output_path must be an absolute path, got %r" % (output_path,)
        )
    output_path = os.path.abspath(output_path)
    if not output_path.endswith(".png"):
        raise InvalidInputError(
            "output_path must end with .png, got %r" % (output_path,)
        )
    if output_path == scene_path:
        raise InvalidInputError("output_path must differ from scene_path")
    width_px = require_int(payload, "width_px", minimum=1, maximum=MAX_DIMENSION_PX)
    height_px = require_int(payload, "height_px", minimum=1, maximum=MAX_DIMENSION_PX)
    device = require_str(payload, "device")
    if device not in RENDER_DEVICES:
        raise InvalidInputError(
            "device must be one of %s; got %r" % (", ".join(RENDER_DEVICES), device)
        )

    if not os.path.isfile(scene_path):
        raise InvalidInputError("scene file does not exist: %s" % (scene_path,))

    import bpy

    scene_loaded = load_scene(scene_path)
    bounds_min, bounds_max = world_geometry_bounds()
    center = [(bounds_min[axis] + bounds_max[axis]) / 2.0 for axis in range(3)]
    extents = [bounds_max[axis] - bounds_min[axis] for axis in range(3)]
    radius = 0.5 * math.sqrt(sum(extent * extent for extent in extents))

    euler, plane_axes = VIEW_TABLE[view]
    direction = _view_direction(euler)

    os.makedirs(os.path.dirname(output_path), exist_ok=True)

    cam_data = bpy.data.cameras.new("lm_view_camera")
    sun_data = bpy.data.lights.new("lm_view_sun", type="SUN")
    cam = bpy.data.objects.new("lm_view_camera", cam_data)
    sun = bpy.data.objects.new("lm_view_sun", sun_data)
    scene = bpy.context.scene
    scene.collection.objects.link(cam)
    scene.collection.objects.link(sun)
    sun_data.energy = SUN_ENERGY
    sun.rotation_euler = SUN_ROTATION_RADIANS
    # Capture before the rig is removed; the result is built from locals so
    # no removed datablock is ever touched.
    sensor_width_mm = float(cam_data.sensor_width)

    try:
        if view == "perspective":
            if radius <= 0.0:
                raise InvalidInputError(
                    "geometry is degenerate (zero bounding sphere); cannot "
                    "frame a perspective view"
                )
            cam_data.type = "PERSP"
            cam_data.lens = PERSPECTIVE_LENS_MM
            # sensor_fit AUTO applies sensor_width to the larger resolution
            # dimension, so the narrower (binding) half-FOV is the one along
            # the smaller dimension.
            larger = max(width_px, height_px)
            smaller = min(width_px, height_px)
            half_fov = math.atan(
                (cam_data.sensor_width / 2.0) * (smaller / larger) / cam_data.lens
            )
            # Exact bounding-sphere tangent cone: the sphere of radius
            # r subtends asin(r/d), so d = r / sin(half_fov) * margin fits.
            distance = radius / math.sin(half_fov) * FRAMING_MARGIN
            ortho_scale = None
        else:
            u_axis, v_axis = plane_axes
            # ortho_scale spans the horizontal extent; the vertical extent
            # is ortho_scale * height/width. Fit the silhouette in both.
            ortho_scale = (
                max(extents[u_axis], extents[v_axis] * width_px / height_px)
                * FRAMING_MARGIN
            )
            if ortho_scale <= 0.0:
                raise InvalidInputError(
                    "geometry is degenerate (zero extent in the view plane); "
                    "cannot frame an orthographic view"
                )
            cam_data.type = "ORTHO"
            cam_data.ortho_scale = ortho_scale
            distance = radius * 2.0 + 1.0

        cam_data.clip_start = max(1e-4, distance / 100.0)
        cam_data.clip_end = distance + radius + 10.0
        clip_start_m = float(cam_data.clip_start)
        clip_end_m = float(cam_data.clip_end)
        location = tuple(
            center[axis] - distance * direction[axis] for axis in range(3)
        )
        cam.location = location
        cam.rotation_euler = euler
        scene.camera = cam

        scene.render.engine = "CYCLES"
        scene.cycles.device = "CPU" if device == "cpu" else "GPU"
        scene.cycles.samples = RENDER_SAMPLES
        scene.cycles.use_denoising = False
        scene.cycles.seed = 0
        scene.render.resolution_x = width_px
        scene.render.resolution_y = height_px
        scene.render.resolution_percentage = 100
        scene.render.image_settings.file_format = "PNG"
        scene.render.image_settings.color_mode = "RGBA"
        scene.render.image_settings.color_depth = "8"
        scene.render.film_transparent = True
        scene.render.filepath = output_path
        bpy.ops.render.render(write_still=True)
    finally:
        # Ephemeral rig hygiene: the scene is never saved, so removal keeps
        # in-memory state clean for any follow-up work in this process.
        scene.camera = None
        bpy.data.objects.remove(cam, do_unlink=True)
        bpy.data.objects.remove(sun, do_unlink=True)
        bpy.data.cameras.remove(cam_data)
        bpy.data.lights.remove(sun_data)

    return {
        "operation": "view.render",
        "scene_path": scene_path,
        "scene_loaded": scene_loaded,
        "output_path": output_path,
        "view": view,
        "width_px": int(width_px),
        "height_px": int(height_px),
        "device": device,
        "camera": {
            "location_m": [_clean(value) for value in location],
            "rotation_radians": [_clean(value) for value in euler],
            "projection": (
                "perspective" if view == "perspective" else "orthographic"
            ),
            "ortho_scale_m": (
                _clean(ortho_scale) if ortho_scale is not None else None
            ),
            "lens_mm": (
                _clean(PERSPECTIVE_LENS_MM)
                if view == "perspective"
                else None
            ),
            "sensor_width_mm": _clean(sensor_width_mm),
            "clip_start_m": _clean(clip_start_m),
            "clip_end_m": _clean(clip_end_m),
        },
        "framing": {
            "bounds_min_m": [_clean(value) for value in bounds_min],
            "bounds_max_m": [_clean(value) for value in bounds_max],
            "center_m": [_clean(value) for value in center],
            "bounding_radius_m": _clean(radius),
            "camera_distance_m": _clean(distance),
        },
        "settings": {
            "engine": "CYCLES",
            "device": "CPU" if device == "cpu" else "GPU",
            "samples": RENDER_SAMPLES,
            "seed": 0,
            "denoising": False,
            "resolution_x": int(width_px),
            "resolution_y": int(height_px),
            "resolution_percentage": 100,
            "film_transparent": True,
            "file_format": "PNG",
            "color_mode": "RGBA",
            "color_depth": "8",
        },
        "lighting": {
            "sun_energy": _clean(SUN_ENERGY),
            "sun_rotation_radians": [
                _clean(value) for value in SUN_ROTATION_RADIANS
            ],
        },
        # Read-only: the accepted revision is never written by render.
        "saved": False,
    }


def handle_object_transform(payload):
    require_payload(payload)
    reject_unknown_keys(
        payload,
        ("scene_path", "object_id", "translation_m", "rotation_radians", "scale"),
    )
    scene_path = require_scene_path(payload)
    object_id = require_object_id(payload, "object_id")
    translation_m = require_vector(payload, "translation_m")
    rotation_radians = require_vector(payload, "rotation_radians")
    scale = require_finite_number(payload, "scale", minimum=0.0, exclusive=True)

    load_scene(scene_path)
    obj = require_object(payload, "object_id")

    import bpy

    # Blender's native frame is right-handed Z-up with meters as the
    # default unit, matching the LibreModeler canonical frame (DESIGN.md 5,
    # 7): no axis conversion. 'XYZ' Euler mode applies X, then Y, then Z,
    # matching the canonical rotation convention.
    obj.location = translation_m
    obj.rotation_mode = "XYZ"
    obj.rotation_euler = rotation_radians
    obj.scale = (scale, scale, scale)
    bpy.context.view_layer.update()

    save_scene(scene_path)
    return {
        "operation": "object.transform",
        "object_id": object_id,
        "transform": {
            "translation_m": translation_m,
            "rotation_radians": rotation_radians,
            "scale": scale,
        },
        "scene_path": scene_path,
        "saved": True,
    }


def handle_object_set_parent(payload):
    require_payload(payload)
    reject_unknown_keys(
        payload, ("scene_path", "child_id", "parent_id", "keep_world_transform")
    )
    scene_path = require_scene_path(payload)
    child_id = require_object_id(payload, "child_id")
    parent_id = require_object_id(payload, "parent_id")
    keep_world_transform = payload.get("keep_world_transform", True)
    if not isinstance(keep_world_transform, bool):
        raise InvalidInputError("keep_world_transform must be a boolean")

    load_scene(scene_path)
    child = require_object(payload, "child_id")
    parent = require_object(payload, "parent_id")
    if child is parent:
        raise InvalidInputError(
            "child_id and parent_id refer to the same object '%s'" % child_id
        )
    ancestor = parent
    while ancestor is not None:
        if ancestor is child:
            raise InvalidInputError(
                "parenting '%s' under '%s' would create a cycle" % (child_id, parent_id)
            )
        ancestor = ancestor.parent

    import bpy
    import mathutils

    saved_world = child.matrix_world.copy()
    child.parent = parent
    if keep_world_transform:
        # Preserve the child's world transform: reset the parent inverse
        # and let Blender recompute the local transform (verified on
        # Blender 5.3.0; see assignments/LM-007).
        child.matrix_parent_inverse = mathutils.Matrix.Identity(4)
        child.matrix_world = saved_world
    bpy.context.view_layer.update()

    save_scene(scene_path)
    return {
        "operation": "object.set_parent",
        "child_id": child_id,
        "parent_id": parent_id,
        "keep_world_transform": keep_world_transform,
        "scene_path": scene_path,
        "saved": True,
    }


def handle_object_join(payload):
    require_payload(payload)
    reject_unknown_keys(payload, ("scene_path", "target_id", "source_ids"))
    scene_path = require_scene_path(payload)
    target_id = require_object_id(payload, "target_id")
    source_ids_raw = payload.get("source_ids")
    if not isinstance(source_ids_raw, list) or not source_ids_raw:
        raise InvalidInputError("source_ids must be a non-empty list of object ids")
    source_ids = []
    for index, item in enumerate(source_ids_raw):
        if not isinstance(item, str) or not item:
            raise InvalidInputError("source_ids[%d] must be a non-empty string" % index)
        source_ids.append(validate_object_token(item, "source_ids[%d]" % index))
    if len(set(source_ids)) != len(source_ids):
        raise InvalidInputError("source_ids contains duplicate object ids")
    if target_id in source_ids:
        raise InvalidInputError(
            "target_id '%s' must not also appear in source_ids" % target_id
        )

    load_scene(scene_path)
    target = require_object(payload, "target_id")
    # Resolve every source explicitly so the error names the first missing id.
    sources = []
    for object_id in source_ids:
        obj = find_object_by_id(object_id)
        if obj is None:
            raise InvalidInputError(
                "source_ids: object '%s' not found in scene" % object_id
            )
        sources.append((object_id, obj))
    for object_id, obj in [(target_id, target)] + sources:
        if obj.type != "MESH":
            raise InvalidInputError(
                "object '%s' must be a mesh to participate in a join (got %s)"
                % (object_id, obj.type)
            )

    import bpy

    bpy.ops.object.select_all(action="DESELECT")
    target.select_set(True)
    for _, obj in sources:
        obj.select_set(True)
    bpy.context.view_layer.objects.active = target
    result = bpy.ops.object.join()
    if "FINISHED" not in result:
        raise RuntimeError("join operator returned %r" % (result,))
    bpy.context.view_layer.update()

    save_scene(scene_path)
    return {
        "operation": "object.join",
        "target_id": target_id,
        "joined_ids": source_ids,
        "vertex_count": int(len(target.data.vertices)),
        "scene_path": scene_path,
        "saved": True,
    }


# ---------------------------------------------------------------------------
# Hard-surface composition operations (LM-016; DESIGN.md 7, 8.2, 10)
# ---------------------------------------------------------------------------

# Boolean modifier solver names accepted in payloads (lowercase wire
# form), mapped to the Blender RNA identifiers to try, in preference
# order. Blender 5.0 renamed the fast solver's RNA identifier from
# FAST to FLOAT (blender/blender PR #141686), so the bridge resolves
# the wire name against the identifiers the running build actually
# exposes (probed below, before any mutation).
SOLVER_CANDIDATES = {
    "exact": ("EXACT",),
    "fast": ("FLOAT", "FAST"),
}

# Bevel limit-method wire forms mapped to Blender's RNA identifiers.
LIMIT_METHOD_NAMES = {"none": "NONE", "angle": "ANGLE", "weight": "WEIGHT"}

# Default bevel angle limit (radians) when limit_method is "angle".
DEFAULT_BEVEL_ANGLE_RADIANS = math.radians(30.0)

# Wire operation name -> Blender boolean modifier operation.
BOOLEAN_OPERATION_BY_NAME = {
    "mesh.boolean_union": "UNION",
    "mesh.boolean_difference": "DIFFERENCE",
    "mesh.boolean_intersect": "INTERSECT",
}


def topology_counts(obj):
    """Vertex/edge/face counts of a mesh object (LM-016 topology records)."""
    mesh = obj.data
    return {
        "vertices": int(len(mesh.vertices)),
        "edges": int(len(mesh.edges)),
        "faces": int(len(mesh.polygons)),
    }


def topology_record(before, after):
    """The LM-016 topology-change document for one mutation."""
    return {
        "vertices_before": before["vertices"],
        "edges_before": before["edges"],
        "faces_before": before["faces"],
        "vertices_after": after["vertices"],
        "edges_after": after["edges"],
        "faces_after": after["faces"],
    }


def count_nonfinite_coordinates(obj):
    """Non-finite components of the stored (object-space) vertex coordinates.

    Mirrors the LM-008 measurement convention: the mesh data itself, so a
    degenerate boolean result is diagnosable even when world bounds would
    poison every axis (IEEE 754: a NaN times a zero matrix entry is NaN).
    """
    count = 0
    for vertex in obj.data.vertices:
        for component in vertex.co:
            if not math.isfinite(component):
                count += 1
    return count


def require_finite_topology_result(obj, context):
    """Raises [`NumericalFailureError`] when `obj` has non-finite coordinates.

    `context` names the operation and object for the diagnostic message.
    """
    count = count_nonfinite_coordinates(obj)
    if count:
        raise NumericalFailureError(
            "%s produced %d non-finite coordinate component(s) on object '%s'; "
            "the accepted revision was not saved" % (context, count, tracked_id(obj))
        )


def apply_modifier_to_object(obj, modifier_name):
    """Applies one modifier on `obj` (made the active object) via ``bpy.ops``.

    Any operator failure raises; callers translate it into a
    [`NumericalFailureError`] with the numerical diagnostics.
    """
    import bpy

    bpy.ops.object.select_all(action="DESELECT")
    obj.select_set(True)
    bpy.context.view_layer.objects.active = obj
    result = bpy.ops.object.modifier_apply(modifier=modifier_name)
    if "FINISHED" not in result:
        raise RuntimeError("modifier_apply returned %r" % (result,))
    bpy.context.view_layer.update()


def handle_mesh_boolean(payload, operation):
    """Boolean union/difference/intersect (LM-016).

    Applies one BOOLEAN modifier per operand to the target in operand
    order (sequential application is equivalent to a single multi-operand
    boolean), removes the operand objects, and saves the accepted
    revision. The target keeps its ``lm_object_id`` (requirement: object
    identity survives composition). All validation runs before the scene
    is loaded; any failure leaves the file untouched.
    """
    require_payload(payload)
    reject_unknown_keys(payload, ("scene_path", "target_id", "operand_ids", "solver"))
    scene_path = require_scene_path(payload)
    target_id = require_object_id(payload, "target_id")
    operand_ids_raw = payload.get("operand_ids")
    if not isinstance(operand_ids_raw, list) or not operand_ids_raw:
        raise InvalidInputError("operand_ids must be a non-empty list of object ids")
    operand_ids = []
    for index, item in enumerate(operand_ids_raw):
        if not isinstance(item, str) or not item:
            raise InvalidInputError("operand_ids[%d] must be a non-empty string" % index)
        operand_ids.append(validate_object_token(item, "operand_ids[%d]" % index))
    if len(set(operand_ids)) != len(operand_ids):
        raise InvalidInputError("operand_ids contains duplicate object ids")
    if target_id in operand_ids:
        raise InvalidInputError(
            "target_id '%s' must not also appear in operand_ids" % target_id
        )
    solver_wire = payload.get("solver", "exact")
    if not isinstance(solver_wire, str) or solver_wire not in SOLVER_CANDIDATES:
        raise InvalidInputError("solver must be one of: exact, fast")

    # Capability probe before any mutation: the running Blender build must
    # expose a solver for the requested wire name (LM-016: expose capability
    # gaps). The fast solver's RNA identifier differs across Blender
    # series (FAST through 4.x, FLOAT from 5.0), so resolve against the
    # identifiers this build actually lists.
    import bpy

    available = {
        item.identifier
        for item in bpy.types.BooleanModifier.bl_rna.properties["solver"].enum_items
    }
    solver = next(
        (name for name in SOLVER_CANDIDATES[solver_wire] if name in available),
        None,
    )
    if solver is None:
        raise CapabilityGapError(
            "boolean solver %r is not available in this Blender build "
            "(available: %s)" % (solver_wire, ", ".join(sorted(available)) or "none")
        )
    boolean_operation = BOOLEAN_OPERATION_BY_NAME[operation]

    load_scene(scene_path)
    target = require_object(payload, "target_id")
    if target.type != "MESH":
        raise InvalidInputError(
            "target_id '%s' must be a mesh (got %s)" % (target_id, target.type)
        )
    # Resolve every operand explicitly so the error names the first missing id.
    operands = []
    for object_id in operand_ids:
        obj = find_object_by_id(object_id)
        if obj is None:
            raise InvalidInputError(
                "operand_ids: object '%s' not found in scene" % object_id
            )
        if obj.type != "MESH":
            raise InvalidInputError(
                "operand_ids: object '%s' must be a mesh (got %s)" % (object_id, obj.type)
            )
        operands.append(obj)

    before = topology_counts(target)
    for operand in operands:
        modifier = target.modifiers.new(type="BOOLEAN", name="lm_boolean")
        modifier.operation = boolean_operation
        modifier.solver = solver
        modifier.object = operand
        try:
            apply_modifier_to_object(target, modifier.name)
        except Exception as err:
            raise NumericalFailureError(
                "%s failed on target '%s' (solver %s, operand '%s', "
                "vertices_before=%d faces_before=%d): %r"
                % (
                    operation,
                    target_id,
                    solver,
                    tracked_id(operand),
                    before["vertices"],
                    before["faces"],
                    err,
                )
            ) from err
    after = topology_counts(target)

    # Numerical diagnostics for difficult inputs (LM-016). An empty result
    # for DIFFERENCE or INTERSECT is legitimate geometry (an operand can
    # consume or miss the target entirely); for UNION the result must
    # contain the non-empty target.
    require_finite_topology_result(target, operation)
    if (
        operation == "mesh.boolean_union"
        and before["vertices"] > 0
        and after["vertices"] == 0
    ):
        raise NumericalFailureError(
            "%s produced an empty result from a non-empty target '%s' "
            "(vertices_before=%d); the accepted revision was not saved"
            % (operation, target_id, before["vertices"])
        )

    # Success path: remove the operands, then save the accepted revision.
    for operand in operands:
        bpy.data.objects.remove(operand, do_unlink=True)
    save_scene(scene_path)
    return {
        "operation": operation,
        "target_id": target_id,
        "removed_operand_ids": operand_ids,
        "modifier": {
            "type": "BOOLEAN",
            "boolean_operation": boolean_operation,
            "solver": solver,
        },
        "topology": topology_record(before, after),
        "scene_path": scene_path,
        "saved": True,
    }


def handle_mesh_bevel(payload):
    """Adds and applies a BEVEL modifier (LM-016).

    Precondition: the object exists and is a mesh. ``width_m`` must be
    finite and greater than zero; ``segments`` at least 1. ``limit_method``
    selects NONE/ANGLE/WEIGHT; ``angle_radians`` (finite, at least 0,
    default 30 degrees) applies when the method is ANGLE; WEIGHT uses the
    mesh's per-edge bevel weights (unset weights produce no visible change).
    """
    require_payload(payload)
    reject_unknown_keys(
        payload,
        (
            "scene_path",
            "object_id",
            "width_m",
            "segments",
            "limit_method",
            "angle_radians",
        ),
    )
    scene_path = require_scene_path(payload)
    object_id = require_object_id(payload, "object_id")
    width_m = require_finite_number(payload, "width_m", minimum=0.0, exclusive=True)
    segments = require_int(payload, "segments", minimum=1)
    limit_method = payload.get("limit_method", "angle")
    if not isinstance(limit_method, str) or limit_method not in LIMIT_METHOD_NAMES:
        raise InvalidInputError("limit_method must be one of: none, angle, weight")
    angle_radians = DEFAULT_BEVEL_ANGLE_RADIANS
    if "angle_radians" in payload:
        angle_radians = require_finite_number(payload, "angle_radians", minimum=0.0)

    load_scene(scene_path)
    obj = require_object(payload, "object_id")
    if obj.type != "MESH":
        raise InvalidInputError(
            "object_id '%s' must be a mesh to bevel (got %s)" % (object_id, obj.type)
        )

    before = topology_counts(obj)
    modifier = obj.modifiers.new(type="BEVEL", name="lm_bevel")
    modifier.width = width_m
    modifier.segments = segments
    modifier.limit_method = LIMIT_METHOD_NAMES[limit_method]
    modifier.angle_limit = angle_radians
    try:
        apply_modifier_to_object(obj, modifier.name)
    except Exception as err:
        raise NumericalFailureError(
            "mesh.bevel failed on object '%s' (width_m=%r segments=%d "
            "limit_method=%s vertices_before=%d faces_before=%d): %r"
            % (
                object_id,
                width_m,
                segments,
                limit_method,
                before["vertices"],
                before["faces"],
                err,
            )
        ) from err
    after = topology_counts(obj)
    require_finite_topology_result(obj, "mesh.bevel")

    save_scene(scene_path)
    return {
        "operation": "mesh.bevel",
        "object_id": object_id,
        "modifier": {
            "type": "BEVEL",
            "width_m": width_m,
            "segments": segments,
            "limit_method": limit_method,
            "angle_radians": angle_radians,
        },
        "topology": topology_record(before, after),
        "scene_path": scene_path,
        "saved": True,
    }


def handle_mesh_array(payload):
    """Adds and applies an ARRAY modifier producing a pattern (LM-016).

    Precondition: the object exists and is a mesh. ``count`` instances at
    a constant object-space ``offset_m`` per instance (relative and object
    offsets are out of scope). ``count`` of 1 is the identity pattern.
    """
    require_payload(payload)
    reject_unknown_keys(payload, ("scene_path", "object_id", "count", "offset_m"))
    scene_path = require_scene_path(payload)
    object_id = require_object_id(payload, "object_id")
    count = require_int(payload, "count", minimum=1)
    offset_m = require_vector(payload, "offset_m")

    load_scene(scene_path)
    obj = require_object(payload, "object_id")
    if obj.type != "MESH":
        raise InvalidInputError(
            "object_id '%s' must be a mesh to array (got %s)" % (object_id, obj.type)
        )

    before = topology_counts(obj)
    modifier = obj.modifiers.new(type="ARRAY", name="lm_array")
    modifier.count = count
    modifier.use_relative_offset = False
    modifier.use_object_offset = False
    # The constant offset only takes effect when its switch is on (the
    # API default is off), so enable it explicitly.
    modifier.use_constant_offset = True
    modifier.constant_offset_displace = offset_m
    try:
        apply_modifier_to_object(obj, modifier.name)
    except Exception as err:
        raise NumericalFailureError(
            "mesh.array failed on object '%s' (count=%d offset_m=%r "
            "vertices_before=%d faces_before=%d): %r"
            % (
                object_id,
                count,
                offset_m,
                before["vertices"],
                before["faces"],
                err,
            )
        ) from err
    after = topology_counts(obj)
    require_finite_topology_result(obj, "mesh.array")

    save_scene(scene_path)
    return {
        "operation": "mesh.array",
        "object_id": object_id,
        "modifier": {
            "type": "ARRAY",
            "count": count,
            "offset_m": offset_m,
        },
        "topology": topology_record(before, after),
        "scene_path": scene_path,
        "saved": True,
    }


def handle_object_apply_modifiers(payload):
    """Applies every live modifier on a mesh object in stack order (LM-016).

    Precondition: the object exists and is a mesh. This is the general
    modifier-application hook: staged ``.blend`` files may carry modifiers
    from any Blender workflow, and each application is recorded (name and
    type) together with the topology change. An empty stack is a successful
    no-op. The dedicated LM-016 operations bake their modifiers
    immediately, so bridge-driven scenes normally reach here with no live
    modifiers.
    """
    require_payload(payload)
    reject_unknown_keys(payload, ("scene_path", "object_id"))
    scene_path = require_scene_path(payload)
    object_id = require_object_id(payload, "object_id")

    load_scene(scene_path)
    obj = require_object(payload, "object_id")
    if obj.type != "MESH":
        raise InvalidInputError(
            "object_id '%s' must be a mesh to apply modifiers (got %s)"
            % (object_id, obj.type)
        )

    before = topology_counts(obj)
    applied = []
    while obj.modifiers:
        modifier = obj.modifiers[0]
        name = modifier.name
        modifier_type = modifier.type
        try:
            apply_modifier_to_object(obj, name)
        except Exception as err:
            raise NumericalFailureError(
                "object.apply_modifiers failed on object '%s' at modifier %r "
                "(type %s, %d of %d applied, vertices_before=%d faces_before=%d): %r"
                % (
                    object_id,
                    name,
                    modifier_type,
                    len(applied),
                    len(applied) + 1,
                    before["vertices"],
                    before["faces"],
                    err,
                )
            ) from err
        applied.append({"name": name, "type": modifier_type})
    after = topology_counts(obj)
    require_finite_topology_result(obj, "object.apply_modifiers")

    save_scene(scene_path)
    return {
        "operation": "object.apply_modifiers",
        "object_id": object_id,
        "applied": applied,
        "topology": topology_record(before, after),
        "scene_path": scene_path,
        "saved": True,
    }


def require_material_intent(payload):
    """Validates the ``intent`` field of a ``material.assign`` payload.

    Returns the intent as a normalized dict with keys ``base_color``
    (four floats in [0, 1]), ``roughness``, ``metallic`` (each in [0, 1])
    and ``base_color_image`` / ``roughness_image`` / ``normal_image``
    (each ``None`` or ``{"path", "color_space", "sha256?"}``).

    Image ``path`` values are absolute: the launcher resolves the
    project-relative core references against the project root (with
    lexical, canonical-containment and checksum checks) before spawning
    the job, so this layer only re-checks that what arrived is an
    existing file — defense in depth, never the primary safety check.

    # Errors

    `InvalidInputError` for a missing/unknown/invalid field, out-of-range
    or non-finite numbers, or an image reference that is not a dict,
    lacks an explicit color space, or points at a file that does not
    exist (every missing file is reported together, not just the first).
    """
    intent = payload.get("intent")
    if not isinstance(intent, dict):
        raise InvalidInputError("intent must be a JSON object")
    reject_unknown_keys(
        intent,
        (
            "base_color",
            "roughness",
            "metallic",
            "base_color_image",
            "roughness_image",
            "normal_image",
        ),
    )

    base_color_raw = intent.get("base_color")
    if not isinstance(base_color_raw, list) or len(base_color_raw) != 4:
        raise InvalidInputError("base_color must be a list of 4 numbers in [0, 1]")
    base_color = []
    for index, item in enumerate(base_color_raw):
        if isinstance(item, bool) or not isinstance(item, (int, float)):
            raise InvalidInputError("base_color[%d] must be a number" % index)
        item = float(item)
        if not math.isfinite(item):
            raise InvalidInputError("base_color[%d] must be a finite number" % index)
        if not 0.0 <= item <= 1.0:
            raise InvalidInputError(
                "base_color[%d] must be within [0, 1], got %r" % (index, item)
            )
        base_color.append(item)

    scalars = {}
    for key in ("roughness", "metallic"):
        value = intent.get(key)
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            raise InvalidInputError("%s must be a number" % key)
        value = float(value)
        if not math.isfinite(value):
            raise InvalidInputError("%s must be a finite number" % key)
        if not 0.0 <= value <= 1.0:
            raise InvalidInputError("%s must be within [0, 1], got %r" % (key, value))
        scalars[key] = value

    normalized = {}
    missing = []
    for key, role in (
        ("base_color_image", "base_color"),
        ("roughness_image", "roughness"),
        ("normal_image", "normal"),
    ):
        reference = intent.get(key)
        if reference is None:
            normalized[key] = None
            continue
        if not isinstance(reference, dict):
            raise InvalidInputError("%s must be a JSON object or null" % key)
        reject_unknown_keys(reference, ("path", "color_space", "sha256"))
        path = require_str(reference, "path")
        if not os.path.isabs(path):
            raise InvalidInputError(
                "%s.path must be an absolute path resolved by the launcher, got %r"
                % (key, path)
            )
        color_space = reference.get("color_space")
        if color_space not in COLOR_SPACES:
            raise InvalidInputError(
                "%s.color_space must be one of %s, got %r (it is explicit: no "
                "default exists)" % (key, ", ".join(sorted(COLOR_SPACES)), color_space)
            )
        checksum = reference.get("sha256")
        if checksum is not None:
            if not isinstance(checksum, str) or len(checksum) != 64 or any(
                c not in "0123456789abcdef" for c in checksum
            ):
                raise InvalidInputError(
                    "%s.sha256 must be 64 lowercase hex characters" % key
                )
        if not os.path.isfile(path):
            missing.append("%s: '%s'" % (role, path))
        normalized[key] = {
            "role": role,
            "path": path,
            "color_space": COLOR_SPACES[color_space],
            "sha256": checksum,
        }
    if missing:
        raise InvalidInputError(
            "image file(s) not found: %s" % "; ".join(missing)
        )
    normalized["base_color"] = base_color
    normalized["roughness"] = scalars["roughness"]
    normalized["metallic"] = scalars["metallic"]
    return normalized


def handle_material_assign(payload):
    """Assigns a material intent to a tracked mesh object (LM-019).

    Realizes the portable core intent (DESIGN.md 9.1) as a Blender
    material: a freshly built Principled BSDF graph carrying the base
    color, roughness and metallic constants, plus image textures with
    their explicit color spaces (``sRGB`` / ``Non-Color``). Materials are
    tracked by the ``lm_material_id`` custom property, so reassigning the
    same material id updates the existing datablock in place — material
    revisions evolve without geometry revisions.

    Gaps are recorded, not hidden: base-color alpha below 1 is reported
    as an unsupported feature (the material stays opaque; blend settings
    are not changed), and a mesh without a UV map is reported too
    (image textures are still linked, but cannot be sampled).

    The scene file is saved only after every validation and every scene
    mutation succeeded; a rejected request never touches it.
    """
    require_payload(payload)
    reject_unknown_keys(
        payload, ("scene_path", "object_id", "material_id", "intent", "require_uvs")
    )
    scene_path = require_scene_path(payload)
    object_id = require_object_id(payload, "object_id")
    material_id = require_object_id(payload, "material_id")
    intent = require_material_intent(payload)
    # Caller policy (LM-020 acceptance: "missing UVs fail when a
    # requested texture deliverable requires them"): when `require_uvs`
    # is true, an intent carrying image references needs a UV layer on
    # the target object, and the request fails *before any mutation* if
    # the layer is missing. The default (false) keeps the LM-019
    # permissive behavior: the material is assigned and linked, and the
    # missing-UV gap is recorded in the result.
    require_uvs = payload.get("require_uvs", False)
    if not isinstance(require_uvs, bool):
        raise InvalidInputError("require_uvs must be a boolean")

    scene_loaded = load_scene(scene_path)
    obj = require_object(payload, "object_id")
    if obj.type != "MESH":
        raise InvalidInputError(
            "material.assign requires a mesh object, '%s' is %s" % (object_id, obj.type)
        )

    carries_images = any(
        intent[key] is not None
        for key in ("base_color_image", "roughness_image", "normal_image")
    )
    if require_uvs and carries_images and len(obj.data.uv_layers) == 0:
        raise InvalidInputError(
            "require_uvs: object '%s' has no UV map; a texture deliverable "
            "requires UV coordinates (run mesh.uv_unwrap on the object first)"
            % object_id
        )

    import bpy

    # Find or create the material datablock for this stable id.
    material = None
    for candidate in bpy.data.materials:
        if candidate.get(MATERIAL_ID_PROPERTY) == material_id:
            material = candidate
            break
    if material is None:
        material = bpy.data.materials.new(name=material_id)
        material[MATERIAL_ID_PROPERTY] = material_id

    # Build the shader graph deterministically: clear whatever the
    # datablock carried (a fresh datablock's default Principled graph)
    # and realize the intent from scratch, so reassignments never leave
    # stale nodes behind.
    tree = material.node_tree
    nodes = tree.nodes
    links = tree.links
    nodes.clear()
    output = nodes.new("ShaderNodeOutputMaterial")
    bsdf = nodes.new("ShaderNodeBsdfPrincipled")
    links.new(bsdf.outputs["BSDF"], output.inputs["Surface"])

    base_color = intent["base_color"]
    bsdf.inputs["Base Color"].default_value = (
        base_color[0],
        base_color[1],
        base_color[2],
        1.0,
    )
    bsdf.inputs["Roughness"].default_value = intent["roughness"]
    bsdf.inputs["Metallic"].default_value = intent["metallic"]

    unsupported_features = []
    if base_color[3] < 1.0:
        # Transparency is out of LM-019 scope: the core intent records
        # the requested alpha, and this layer reports the gap instead of
        # changing the render blend settings (core/material.rs note).
        unsupported_features.append(
            "base color alpha %.6f below 1: transparency not realized "
            "(material realized opaque)" % base_color[3]
        )

    # Replace this material's images from any previous assignment: the
    # node tree was just cleared, so the old tagged datablocks have no
    # users left (shared ones are kept) and repeated assignments do not
    # accumulate orphans in the saved file.
    for image in list(bpy.data.images):
        if image.get(MATERIAL_ID_PROPERTY) == material_id and image.users == 0:
            bpy.data.images.remove(image)

    image_records = []
    for key in ("base_color_image", "roughness_image", "normal_image"):
        reference = intent[key]
        if reference is None:
            continue
        try:
            image = bpy.data.images.load(reference["path"], check_existing=False)
        except Exception as err:
            raise InvalidInputError(
                "image '%s' could not be loaded: %s" % (reference["path"], err)
            ) from err
        image[MATERIAL_ID_PROPERTY] = material_id
        image.colorspace_settings.name = reference["color_space"]
        texture = nodes.new("ShaderNodeTexImage")
        texture.image = image
        if reference["role"] == "normal":
            # Tangent-space normal maps go through a Normal Map node.
            normal = nodes.new("ShaderNodeNormalMap")
            links.new(texture.outputs["Color"], normal.inputs["Color"])
            links.new(normal.outputs["Normal"], bsdf.inputs["Normal"])
        elif reference["role"] == "base_color":
            links.new(texture.outputs["Color"], bsdf.inputs["Base Color"])
        else:
            links.new(texture.outputs["Color"], bsdf.inputs["Roughness"])
        width, height = image.size
        image_records.append(
            {
                "role": reference["role"],
                "path": reference["path"],
                "color_space": reference["color_space"],
                "width_px": int(width),
                "height_px": int(height),
            }
        )

    has_uv_map = len(obj.data.uv_layers) > 0
    if image_records and not has_uv_map:
        unsupported_features.append(
            "image textures require UV coordinates; object '%s' has no UV map "
            "(textures linked but not sampleable)" % object_id
        )

    # Attach the material to the object's slots (idempotent: a reassign
    # finds the datablock already present and adds no duplicate).
    already_assigned = False
    for slot_material in obj.data.materials:
        if slot_material is material:
            already_assigned = True
    if not already_assigned:
        obj.data.materials.append(material)

    save_scene(scene_path)
    return {
        "operation": "material.assign",
        "scene_path": scene_path,
        "scene_loaded": scene_loaded,
        "object_id": object_id,
        "material_id": material_id,
        "material_name": material.name,
        "has_uv_map": bool(has_uv_map),
        "require_uvs": require_uvs,
        "images": image_records,
        "unsupported_features": unsupported_features,
        "saved": True,
    }


# ---------------------------------------------------------------------------
# UV operations (LM-020; DESIGN.md 9.1 "validate material assignments and
# UV availability for texture-based deliverables"; docs/uv.md)
# ---------------------------------------------------------------------------


def uv_layer_names(obj):
    """Sorted names of every UV layer on `obj`'s mesh (LM-020 tracking).

    Empty for non-mesh objects and for meshes without UV layers.
    """
    if obj.type != "MESH":
        return []
    return sorted(layer.name for layer in obj.data.uv_layers)


def unwrap_mesh_uv(obj):
    """Runs the documented initial UV method on `obj` (LM-020).

    ``bpy.ops.uv.smart_project`` with the fixed ``UV_ANGLE_LIMIT`` /
    ``UV_ISLAND_MARGIN`` parameters (verified deterministic across
    processes against Blender 5.3.0; see the constant block and
    docs/uv.md). The operation creates the UV layer that UV-less meshes
    need and updates the existing active layer in place otherwise.
    """
    import bpy

    bpy.context.view_layer.objects.active = obj
    for selected in bpy.context.selected_objects:
        selected.select_set(False)
    obj.select_set(True)
    bpy.ops.object.mode_set(mode="EDIT")
    bpy.ops.mesh.select_all(action="SELECT")
    bpy.ops.uv.smart_project(
        angle_limit=UV_ANGLE_LIMIT, island_margin=UV_ISLAND_MARGIN
    )
    bpy.ops.object.mode_set(mode="OBJECT")


def collect_uv_data(obj):
    """Reads the active UV layer of `obj` into JSON-safe Python values.

    Returns a dict with:

    - ``uv_layers``: sorted names of every UV layer (tracking);
    - ``active_uv_layer``: the active layer name, or ``None``;
    - ``loop_count``: loops in the active layer (0 without one);
    - ``coordinates``: ``[[u, v], ...]`` for every loop (internal —
      never sent over the protocol; non-finite values cannot travel
      through JSON and are counted by the validation instead);
    - ``face_boxes``: per-polygon UV bounding boxes
      ``[u_min, v_min, u_max, v_max]`` (faces without a layer: none);
    - ``coordinates_sha256``: deterministic digest of the coordinate
      list (same geometry and method reproduce the same digest across
      processes), or ``None`` without an active layer.
    """
    if obj.type != "MESH" or obj.data.uv_layers.active is None:
        return {
            "uv_layers": uv_layer_names(obj),
            "active_uv_layer": None,
            "loop_count": 0,
            "coordinates": [],
            "face_boxes": [],
            "coordinates_sha256": None,
        }

    layer = obj.data.uv_layers.active
    coordinates = [[float(item.uv[0]), float(item.uv[1])] for item in layer.data]
    face_boxes = []
    for polygon in obj.data.polygons:
        loop_us = [coordinates[index][0] for index in polygon.loop_indices]
        loop_vs = [coordinates[index][1] for index in polygon.loop_indices]
        face_boxes.append(
            [min(loop_us), min(loop_vs), max(loop_us), max(loop_vs)]
        )
    # repr() is deterministic for the same float bits (shortest
    # round-trip representation); the digest pins the coordinate set
    # without putting floats on the wire.
    digest = hashlib.sha256(repr(coordinates).encode("utf-8")).hexdigest()
    return {
        "uv_layers": uv_layer_names(obj),
        "active_uv_layer": layer.name,
        "loop_count": len(coordinates),
        "coordinates": coordinates,
        "face_boxes": face_boxes,
        "coordinates_sha256": digest,
    }


def validate_uv_data(data):
    """Validates collected UV data (LM-020 requirement 2).

    Reports, for the active layer:

    - ``in_range``: whether every loop coordinate lies in [0, 1] within
      ``UV_RANGE_EPSILON`` (``None`` without an active layer);
    - ``out_of_range_loops``: loops outside that range or non-finite;
    - ``overlapping_face_pairs`` / ``overlap_examples``: face UV
      bounding boxes whose intersection exceeds ``UV_OVERLAP_EPSILON``
      in both axes (positive area). Examples are capped at
      ``UV_OVERLAP_EXAMPLE_LIMIT``; the total count is exact.
    - ``bounds``: min/max over finite coordinates, or ``None``.
    """
    coordinates = data["coordinates"]
    active = data["active_uv_layer"] is not None

    finite = [
        (u, v)
        for (u, v) in coordinates
        if math.isfinite(u) and math.isfinite(v)
    ]
    out_of_range = 0
    for (u, v) in coordinates:
        if not (math.isfinite(u) and math.isfinite(v)):
            out_of_range += 1
        elif (
            u < -UV_RANGE_EPSILON
            or u > 1.0 + UV_RANGE_EPSILON
            or v < -UV_RANGE_EPSILON
            or v > 1.0 + UV_RANGE_EPSILON
        ):
            out_of_range += 1

    boxes = data["face_boxes"]
    pairs = []
    for i in range(len(boxes)):
        for j in range(i + 1, len(boxes)):
            a = boxes[i]
            b = boxes[j]
            width = min(a[2], b[2]) - max(a[0], b[0])
            height = min(a[3], b[3]) - max(a[1], b[1])
            if width > UV_OVERLAP_EPSILON and height > UV_OVERLAP_EPSILON:
                pairs.append({"face_a": i, "face_b": j, "area": width * height})

    bounds = None
    if finite:
        bounds = {
            "u_min": min(uv[0] for uv in finite),
            "u_max": max(uv[0] for uv in finite),
            "v_min": min(uv[1] for uv in finite),
            "v_max": max(uv[1] for uv in finite),
        }
    return {
        "in_range": (out_of_range == 0) if active else None,
        "out_of_range_loops": out_of_range,
        "overlapping_face_pairs": len(pairs),
        "overlap_examples": pairs[:UV_OVERLAP_EXAMPLE_LIMIT],
        "bounds": bounds,
    }


def uv_result_fields(data, validation):
    """The shared protocol fields of the two UV operation results."""
    return {
        "uv_layers": data["uv_layers"],
        "active_uv_layer": data["active_uv_layer"],
        "loop_count": data["loop_count"],
        "coordinates_sha256": data["coordinates_sha256"],
        "validation": validation,
    }


def handle_mesh_uv_unwrap(payload):
    """Generates UVs for one tracked mesh object with the documented
    initial method (LM-020) and saves the scene.

    The result records the UV layer assignment (all layer names), the
    active layer, the loop count, a deterministic coordinate digest and
    the post-unwrap validation summary (in-range / out-of-range /
    overlapping face pairs), so a generated UV set is checked at
    creation time. The scene file is saved only after the unwrap and
    every validation succeeded.
    """
    require_payload(payload)
    reject_unknown_keys(payload, ("scene_path", "object_id"))
    scene_path = require_scene_path(payload)
    object_id = require_object_id(payload, "object_id")

    scene_loaded = load_scene(scene_path)
    obj = require_object(payload, "object_id")
    if obj.type != "MESH":
        raise InvalidInputError(
            "mesh.uv_unwrap requires a mesh object, '%s' is %s" % (object_id, obj.type)
        )

    unwrap_mesh_uv(obj)
    data = collect_uv_data(obj)
    validation = validate_uv_data(data)

    save_scene(scene_path)
    result = {
        "operation": "mesh.uv_unwrap",
        "scene_path": scene_path,
        "scene_loaded": scene_loaded,
        "object_id": object_id,
    }
    result.update(uv_result_fields(data, validation))
    result["saved"] = True
    return result


def handle_mesh_uv_validate(payload):
    """Validates the UV assignment of one tracked mesh object (LM-020).

    Read-only, like ``mesh.inspect``: the accepted revision is never
    written. Reports UV presence, the layer assignment and validation of
    the active layer (missing coordinates, out-of-range loops,
    overlapping face pairs).
    """
    require_payload(payload)
    reject_unknown_keys(payload, ("scene_path", "object_id"))
    scene_path = require_scene_path(payload)
    object_id = require_object_id(payload, "object_id")

    scene_loaded = load_scene(scene_path)
    obj = require_object(payload, "object_id")
    if obj.type != "MESH":
        raise InvalidInputError(
            "mesh.uv_validate requires a mesh object, '%s' is %s" % (object_id, obj.type)
        )

    data = collect_uv_data(obj)
    validation = validate_uv_data(data)
    result = {
        "operation": "mesh.uv_validate",
        "scene_path": scene_path,
        "scene_loaded": scene_loaded,
        "object_id": object_id,
        "has_uv_layer": data["active_uv_layer"] is not None,
    }
    result.update(uv_result_fields(data, validation))
    result["saved"] = False
    return result


# ---------------------------------------------------------------------------
# Asset delivery: GLB export + isolated re-import (LM-021)
# ---------------------------------------------------------------------------


def require_target_path(payload, key, extension):
    """Returns the absolute, normalized artifact path with `extension`."""
    value = require_str(payload, key)
    if not os.path.isabs(value):
        raise InvalidInputError("%s must be an absolute path, got %r" % (key, value))
    value = os.path.abspath(value)
    if not value.endswith(extension):
        raise InvalidInputError(
            "%s must end with %s, got %r" % (key, extension, value)
        )
    return value


def principled_constants(material):
    """The material's Principled BSDF constants, or ``None`` per input.

    Returns ``(base_color, roughness, metallic)``. An input reports
    ``None`` when the material has no Principled BSDF node **or when the
    input is driven by a node link**: a linked socket's default is not
    part of the shading result, and the glTF exporter omits the
    corresponding factor for linked inputs (probe-verified on 5.3.0:
    ``baseColorTexture`` present, no ``baseColorFactor`` written, and
    the re-imported socket carries a fresh default with the texture
    linked). The delivery comparison treats a ``None`` pair as "no
    portable constant" and a presence mismatch as a failure.
    """
    node_tree = material.node_tree
    if node_tree is None:
        return None, None, None
    bsdf = node_tree.nodes.get("Principled BSDF")
    if bsdf is None:
        return None, None, None
    base_color_socket = bsdf.inputs["Base Color"]
    roughness_socket = bsdf.inputs["Roughness"]
    metallic_socket = bsdf.inputs["Metallic"]
    base_color = (
        None
        if base_color_socket.is_linked
        else [_clean(channel) for channel in base_color_socket.default_value]
    )
    roughness = (
        None
        if roughness_socket.is_linked
        else _clean(roughness_socket.default_value)
    )
    metallic = (
        None
        if metallic_socket.is_linked
        else _clean(metallic_socket.default_value)
    )
    return base_color, roughness, metallic


def image_node_images(node_tree):
    """Every distinct image datablock wired into `node_tree`, in node order."""
    images = []
    seen = []
    for node in node_tree.nodes:
        if node.bl_idname != "ShaderNodeTexImage" or node.image is None:
            continue
        image = node.image
        if any(entry.as_pointer() == image.as_pointer() for entry in seen):
            continue
        seen.append(image)
        images.append(image)
    return images


def collect_native_material_facts(material):
    """One material's native facts at export time (LM-021).

    The constants and image dependencies are read exactly the way the
    glTF exporter consumes them (Principled BSDF defaults; image texture
    nodes), so the native evidence and the re-imported evidence are
    apples-to-apples for the delivery report comparison.
    """
    import bpy

    base_color, roughness, metallic = principled_constants(material)
    images = []
    if material.node_tree is not None:
        for image in image_node_images(material.node_tree):
            source_path = None
            if image.filepath:
                source_path = bpy.path.abspath(image.filepath)
            images.append(
                {
                    "name": image.name,
                    "source_path": source_path,
                    "colorspace": image.colorspace_settings.name,
                    "width_px": int(image.size[0]),
                    "height_px": int(image.size[1]),
                }
            )
    return {
        "name": material.name,
        "base_color": base_color,
        "roughness": roughness,
        "metallic": metallic,
        "images": images,
    }


def collect_reimport_material_facts(material):
    """One material's facts after re-import into the isolated workspace.

    Mirrors :func:`collect_native_material_facts` plus the packed flag
    (a GLB embeds images in its buffer, so the external file dependency
    no longer exists as a file — the dependency conversion record).
    """
    base_color, roughness, metallic = principled_constants(material)
    images = []
    if material.node_tree is not None:
        for image in image_node_images(material.node_tree):
            images.append(
                {
                    "name": image.name,
                    "colorspace": image.colorspace_settings.name,
                    "width_px": int(image.size[0]),
                    "height_px": int(image.size[1]),
                    "packed": image.packed_file is not None,
                }
            )
    return {
        "name": material.name,
        "base_color": base_color,
        "roughness": roughness,
        "metallic": metallic,
        "images": images,
    }


def collect_export_object_facts(obj):
    """Per-object facts measured on the native scene at export time.

    Doubles as the native-source per-object evidence (measurements
    *before* export) and as the exporter's view of what entered the
    artifact. ``triangle_count`` is the tessellation-equivalent
    ``Σ (face vertices − 2)`` — the triangulation-aware comparison basis
    (glTF primitives are triangles; raw face counts differ by design
    when the native mesh carries quads).
    """
    mesh = obj.data
    triangle_count = sum(len(face.vertices) - 2 for face in mesh.polygons)
    materials = []
    for slot in obj.material_slots:
        if slot.material is not None:
            materials.append(collect_native_material_facts(slot.material))
    return {
        "object_id": tracked_id(obj),
        "name": obj.name,
        "vertex_count": int(len(mesh.vertices)),
        "face_count": int(len(mesh.polygons)),
        "loop_count": int(len(mesh.loops)),
        "triangle_count": int(triangle_count),
        "dimensions_m": [_clean(dim) for dim in obj.dimensions],
        "uv_layers": sorted(layer.name for layer in mesh.uv_layers),
        "modifier_count": int(len(obj.modifiers)),
        "materials": materials,
    }


def collect_reimport_object_facts(obj):
    """Per-object measurements of a re-imported object (LM-021).

    World-space bounds follow the ``measure_mesh`` finiteness discipline
    (LM-008): computed from ``matrix_world @ v.co`` and reported only
    when every stored coordinate is finite and the world positions are
    finite; otherwise ``null`` (JSON cannot carry NaN).
    """
    mesh = obj.data
    triangle_count = sum(len(face.vertices) - 2 for face in mesh.polygons)
    bounds_min = None
    bounds_max = None
    world = [obj.matrix_world @ vertex.co for vertex in mesh.vertices]
    if world and all(
        math.isfinite(component) for position in world for component in position
    ):
        bounds_min = [
            _clean(min(position[axis] for position in world)) for axis in range(3)
        ]
        bounds_max = [
            _clean(max(position[axis] for position in world)) for axis in range(3)
        ]
    materials = []
    for slot in obj.material_slots:
        if slot.material is not None:
            materials.append(collect_reimport_material_facts(slot.material))
    return {
        "name": obj.name,
        "vertex_count": int(len(mesh.vertices)),
        "edge_count": int(len(mesh.edges)),
        "face_count": int(len(mesh.polygons)),
        "loop_count": int(len(mesh.loops)),
        "triangle_count": int(triangle_count),
        "dimensions_m": [_clean(dim) for dim in obj.dimensions],
        "bounds_min_m": bounds_min,
        "bounds_max_m": bounds_max,
        "uv_layers": sorted(layer.name for layer in mesh.uv_layers),
        "materials": materials,
    }


def read_glb_container_facts(data):
    """glTF container facts from GLB bytes (header + JSON chunk).

    Raises ``RuntimeError`` (mapped to ``backend_failure``) when the
    written file is not a valid GLB v2 container — the exporter just
    wrote it, so a malformed container is a backend defect, never client
    input.
    """
    if len(data) < 20:
        raise RuntimeError("exported GLB is truncated (%d bytes)" % (len(data),))
    magic, version, total_length = struct.unpack("<III", data[:12])
    if magic != GLB_MAGIC or version != 2:
        raise RuntimeError(
            "exported file is not a GLB v2 container (magic 0x%08X, version %d)"
            % (magic, version)
        )
    chunk_length, chunk_type = struct.unpack("<II", data[12:20])
    if chunk_type != GLB_JSON_CHUNK_TYPE:
        raise RuntimeError(
            "GLB first chunk is not JSON (type 0x%08X)" % (chunk_type,)
        )
    if 20 + chunk_length > len(data):
        raise RuntimeError("GLB JSON chunk exceeds the file length")
    gltf = json.loads(data[20 : 20 + chunk_length])
    asset = gltf.get("asset", {})
    return {
        "gltf_version": str(asset.get("version", "")),
        "gltf_generator": str(asset.get("generator", "")),
        "gltf_counts": {
            "meshes": len(gltf.get("meshes", [])),
            "materials": len(gltf.get("materials", [])),
            "images": len(gltf.get("images", [])),
            "nodes": len(gltf.get("nodes", [])),
        },
    }


def handle_asset_export(payload):
    """Exports tracked mesh objects to a new artifact path (LM-021).

    Read-only against the staged native file: the scene is loaded,
    measured and exported, but **never saved** (the response's ``saved``
    field is always false; DESIGN.md 11.2 native preservation). The
    artifact goes to a **new path by default**: an existing target is
    refused unless ``overwrite`` is explicitly ``true`` (DESIGN.md
    11.2: "Export to new paths by default unless overwrite is
    authorized").

    Placement is race-safe because Blender's exporter silently
    overwrites (probe-verified): the exporter writes a unique temporary
    file in the target's directory, then ``os.replace`` (authorized
    overwrite) or ``os.link`` (default — fails ``EEXIST`` if the target
    appeared meanwhile) puts it in place, and the temporary file is
    always removed. Only tested formats are accepted
    (``TESTED_EXPORT_FORMATS``); anything else is a structured
    capability gap.
    """
    require_payload(payload)
    reject_unknown_keys(
        payload,
        ("scene_path", "object_ids", "format", "target_path", "overwrite"),
    )
    scene_path = require_scene_path(payload)
    export_format = require_str(payload, "format")
    if export_format not in TESTED_EXPORT_FORMATS:
        raise CapabilityGapError(
            "export format %r is not in the tested format set (%s); formats are "
            "advertised only after the export/re-import fidelity evaluation "
            "(LM-021, docs/export.md)"
            % (export_format, ", ".join(TESTED_EXPORT_FORMATS))
        )
    target_path = require_target_path(
        payload, "target_path", EXPORT_FORMAT_EXTENSIONS[export_format]
    )
    if target_path == scene_path:
        raise InvalidInputError("target_path must differ from the native scene_path")
    overwrite = payload.get("overwrite", False)
    if not isinstance(overwrite, bool):
        raise InvalidInputError("overwrite must be a boolean")
    if os.path.exists(target_path) and not overwrite:
        raise InvalidInputError(
            "target %r already exists; export writes to a new path by default "
            "(DESIGN.md 11.2) — pass overwrite=true to authorize replacing it"
            % (target_path,)
        )
    target_dir = os.path.dirname(target_path)
    if not os.path.isdir(target_dir):
        raise InvalidInputError(
            "target directory does not exist: %r" % (target_dir,)
        )

    object_ids = None
    raw_ids = payload.get("object_ids")
    if raw_ids is not None:
        if not isinstance(raw_ids, list) or not raw_ids:
            raise InvalidInputError(
                "object_ids must be a non-empty list of object id tokens"
            )
        object_ids = []
        for index, value in enumerate(raw_ids):
            if not isinstance(value, str) or not value:
                raise InvalidInputError(
                    "object_ids[%d] must be a non-empty string" % (index,)
                )
            object_ids.append(validate_object_token(value, "object_ids[%d]" % (index,)))
        if len(set(object_ids)) != len(object_ids):
            raise InvalidInputError("object_ids contains duplicates")

    import bpy

    if not os.path.isfile(scene_path):
        raise InvalidInputError("scene file does not exist: %s" % (scene_path,))
    scene_loaded = load_scene(scene_path)

    # Resolve and select the export set (all validation runs before the
    # exporter writes anything).
    if object_ids is not None:
        selected = []
        for object_id in object_ids:
            obj = find_object_by_id(object_id)
            if obj is None:
                raise InvalidInputError(
                    "object_ids: object '%s' not found in scene" % (object_id,)
                )
            if obj.type != "MESH":
                raise InvalidInputError(
                    "object_ids: object '%s' is %s, not MESH"
                    % (object_id, obj.type)
                )
            selected.append(obj)
    else:
        selected = [obj for obj in bpy.data.objects if obj.type == "MESH"]
    if not selected:
        raise InvalidInputError("scene contains no mesh objects to export")
    # Identity discipline: every exported object must carry a stable
    # lm_object_id (display names are never identities).
    untracked = sorted(obj.name for obj in selected if tracked_id(obj) is None)
    if untracked:
        raise InvalidInputError(
            "mesh object(s) without an lm_object_id cannot be exported: %s"
            % ", ".join(untracked)
        )
    for obj in selected:
        if obj.name not in bpy.context.view_layer.objects:
            raise InvalidInputError(
                "object '%s' is not in the view layer and cannot be exported"
                % (obj.name,)
            )
    use_selection = object_ids is not None
    for obj in bpy.context.view_layer.objects:
        obj.select_set(False)
    for obj in selected:
        obj.select_set(True)
    bpy.context.view_layer.objects.active = selected[0]

    # Explicit exporter settings (no defaults relied on); a build that
    # lacks a required setting reports a structured capability gap.
    rna = bpy.ops.export_scene.gltf.get_rna_type()
    available = {prop.identifier for prop in rna.properties}
    missing = [name for name in REQUIRED_GLTFS_SETTINGS if name not in available]
    if missing:
        raise CapabilityGapError(
            "the glTF exporter is missing required settings: %s" % ", ".join(missing)
        )
    settings = {
        name: value for name, value in GLTF_EXPORT_SETTINGS.items() if name in available
    }

    # Per-object facts are measured on the native scene (pre-export).
    object_facts = [collect_export_object_facts(obj) for obj in selected]

    # Atomic, race-safe artifact placement (Blender's exporter
    # overwrites silently; the bridge enforces the target policy). The
    # temporary name must end in ".glb": the exporter appends the
    # extension itself to any filepath that lacks it (probe-verified on
    # 5.3.0), which would move the artifact off the expected temp path.
    fd, temp_path = tempfile.mkstemp(
        dir=target_dir, prefix=".lm-export-", suffix=".glb"
    )
    os.close(fd)
    try:
        outcome = bpy.ops.export_scene.gltf(
            filepath=temp_path, use_selection=use_selection, **settings
        )
        if "FINISHED" not in outcome:
            raise RuntimeError("glTF exporter returned %r" % (sorted(outcome),))
        if not os.path.isfile(temp_path) or os.path.getsize(temp_path) == 0:
            raise RuntimeError(
                "glTF exporter produced no artifact at %r" % (temp_path,)
            )
        if overwrite:
            os.replace(temp_path, target_path)
        else:
            try:
                os.link(temp_path, target_path)
            except FileExistsError:
                raise InvalidInputError(
                    "target %r appeared during export; export writes to a new "
                    "path by default (DESIGN.md 11.2)" % (target_path,)
                )
            finally:
                if os.path.exists(temp_path):
                    os.unlink(temp_path)
    except BaseException:
        # Never leave a stray temporary artifact behind.
        try:
            if os.path.exists(temp_path):
                os.unlink(temp_path)
        except OSError:
            pass
        raise

    with open(target_path, "rb") as handle:
        data = handle.read()
    facts = read_glb_container_facts(data)

    # Warnings: image dependencies without UV coordinates cannot map.
    warnings = []
    for facts_entry in object_facts:
        if facts_entry["uv_layers"]:
            continue
        image_count = sum(
            len(material["images"]) for material in facts_entry["materials"]
        )
        if image_count:
            warnings.append(
                "object '%s': materials reference %d image(s) but the mesh has "
                "no UV layer; textures will not map"
                % (facts_entry["object_id"], image_count)
            )

    units = bpy.context.scene.unit_settings
    return {
        "operation": "asset.export",
        "scene_path": scene_path,
        "scene_loaded": scene_loaded,
        "format": export_format,
        "target_path": target_path,
        "byte_size": len(data),
        "sha256": hashlib.sha256(data).hexdigest(),
        "gltf_version": facts["gltf_version"],
        "gltf_generator": facts["gltf_generator"],
        "gltf_counts": facts["gltf_counts"],
        "scene_units": {
            "system": units.system,
            "scale_length": float(units.scale_length),
            "length_unit": units.length_unit,
        },
        "objects": object_facts,
        "warnings": warnings,
        # Read-only against the native file: export never saves the scene.
        "saved": False,
    }


def handle_asset_reimport(payload):
    """Imports an artifact into an isolated workspace and measures it.

    Isolation (LM-021 requirement 3): this operation **never loads the
    native scene** — the payload has no ``scene_path`` field at all. The
    handler first clears the factory-startup scene (every object, then
    the orphaned meshes/materials/images), so the measurements reflect
    only what the artifact imported. Like ``mesh.uv_validate`` it is
    read-only: nothing is saved (the response's ``saved`` field is
    always false).
    """
    require_payload(payload)
    reject_unknown_keys(payload, ("glb_path",))
    glb_path = require_target_path(payload, "glb_path", ".glb")
    if not os.path.isfile(glb_path):
        raise InvalidInputError("glb file does not exist: %s" % (glb_path,))

    import bpy

    # Clear the startup scene: the import must be the only content.
    cleared = {}
    for name, collection in (
        ("objects", bpy.data.objects),
        ("meshes", bpy.data.meshes),
        ("materials", bpy.data.materials),
        ("images", bpy.data.images),
    ):
        count = len(collection)
        for datablock in list(collection):
            if name == "objects":
                collection.remove(datablock, do_unlink=True)
            else:
                collection.remove(datablock)
        cleared[name] = count

    outcome = bpy.ops.import_scene.gltf(filepath=glb_path)
    if "FINISHED" not in outcome:
        raise RuntimeError("glTF importer returned %r" % (sorted(outcome),))

    objects = []
    for obj in sorted(bpy.data.objects, key=lambda item: item.name):
        if obj.type == "MESH":
            objects.append(collect_reimport_object_facts(obj))

    return {
        "operation": "asset.reimport",
        "glb_path": glb_path,
        "cleared_datablocks": cleared,
        "imported_object_count": len(objects),
        "objects": objects,
        # Read-only: nothing is saved from the isolated workspace.
        "saved": False,
    }


def dispatch(operation, payload):
    if operation == "health":
        if payload is not None and not isinstance(payload, dict):
            raise ValueError("payload must be a JSON object when present")
        return health()
    if operation == "scene.describe":
        return handle_scene_describe(payload)
    if operation in ("mesh.create_cylinder", "mesh.create_cube", "mesh.create_sphere"):
        return handle_mesh_create(payload, operation)
    if operation == "mesh.create_fixture":
        return handle_mesh_create_fixture(payload)
    if operation == "mesh.inspect":
        return handle_mesh_inspect(payload)
    if operation == "object.transform":
        return handle_object_transform(payload)
    if operation == "object.set_parent":
        return handle_object_set_parent(payload)
    if operation == "object.join":
        return handle_object_join(payload)
    if operation in (
        "mesh.boolean_union",
        "mesh.boolean_difference",
        "mesh.boolean_intersect",
    ):
        return handle_mesh_boolean(payload, operation)
    if operation == "mesh.bevel":
        return handle_mesh_bevel(payload)
    if operation == "mesh.array":
        return handle_mesh_array(payload)
    if operation == "object.apply_modifiers":
        return handle_object_apply_modifiers(payload)
    if operation == "view.render":
        return handle_view_render(payload)
    if operation == "material.assign":
        return handle_material_assign(payload)
    if operation == "mesh.uv_unwrap":
        return handle_mesh_uv_unwrap(payload)
    if operation == "mesh.uv_validate":
        return handle_mesh_uv_validate(payload)
    if operation == "asset.export":
        return handle_asset_export(payload)
    if operation == "asset.reimport":
        return handle_asset_reimport(payload)
    # Unreachable: main() validates the operation against SUPPORTED_OPERATIONS.
    raise ValueError("unreachable operation %r" % (operation,))


def main(argv):
    # Blender passes the full command line in sys.argv; the launcher's
    # arguments follow the last "--" separator. (lists have no rindex)
    separator = None
    for index in range(len(argv) - 1, -1, -1):
        if argv[index] == "--":
            separator = index
            break
    if separator is None:
        print(
            "usage: lm_bridge.py -- <request.json> <response.json>",
            file=sys.stderr,
        )
        return 2
    paths = argv[separator + 1:]
    if len(paths) != 2:
        print(
            "lm_bridge: expected exactly two paths after '--'",
            file=sys.stderr,
        )
        return 2
    request_path, response_path = paths

    request = None
    request_id = None
    operation = None
    try:
        with open(request_path, "r", encoding="utf-8") as handle:
            request = json.load(handle)
        if not isinstance(request, dict):
            raise ValueError("request must be a JSON object")
        request_id = request.get("request_id")
        if not isinstance(request_id, str) or not request_id:
            raise ValueError("request_id must be a non-empty string")
        version = request.get("protocol_version")
        if version != PROTOCOL_VERSION:
            raise ValueError(
                "unsupported protocol_version %r; bridge implements %d"
                % (version, PROTOCOL_VERSION)
            )
        operation = request.get("operation")
        if operation not in SUPPORTED_OPERATIONS:
            raise ValueError(
                "unsupported operation %r; supported: %s"
                % (operation, ", ".join(SUPPORTED_OPERATIONS))
            )
        # Schema-level payload validation belongs to the request check so a
        # malformed payload is classified invalid_input (a client error), not
        # backend_failure. Operation-specific semantics stay in dispatch().
        payload = request.get("payload")
        if payload is not None and not isinstance(payload, dict):
            raise ValueError("payload must be a JSON object when present")
    except Exception as err:
        # Structured error response + non-zero exit: the launcher reads the
        # response first and treats the exit code as corroborating evidence.
        detail = "invalid request: %s" % (err,)
        try:
            write_response(
                response_path,
                error_response(
                    request_id if isinstance(request_id, str) else None,
                    "invalid_input",
                    detail,
                ),
            )
        except OSError:
            pass
        print("lm_bridge: %s" % (detail,), file=sys.stderr)
        return 1

    try:
        result = dispatch(operation, request.get("payload"))
    except InvalidInputError as err:
        # Validated client error: the scene was never mutated or saved.
        write_response(
            response_path,
            error_response(request_id, "invalid_input", "invalid payload: %s" % (err,)),
        )
        print("lm_bridge: invalid payload: %s" % (err,), file=sys.stderr)
        return 1
    except NumericalFailureError as err:
        # Difficult-input geometry failure (LM-016): the scene was never
        # saved; the detail carries the numerical diagnostics.
        write_response(
            response_path,
            error_response(request_id, "numerical_failure", "numerical failure: %s" % (err,)),
        )
        print("lm_bridge: numerical failure: %s" % (err,), file=sys.stderr)
        return 1
    except CapabilityGapError as err:
        # Well-formed request, capability unavailable in this build
        # (LM-016): the scene was never saved.
        write_response(
            response_path,
            error_response(request_id, "capability_gap", "capability gap: %s" % (err,)),
        )
        print("lm_bridge: capability gap: %s" % (err,), file=sys.stderr)
        return 1
    except Exception as err:
        try:
            write_response(
                response_path,
                error_response(request_id, "backend_failure", "operation failed: %s" % (err,)),
            )
        except OSError:
            pass
        print("lm_bridge: operation failed: %s" % (err,), file=sys.stderr)
        return 1

    write_response(
        response_path,
        {
            "protocol_version": PROTOCOL_VERSION,
            "request_id": request_id,
            "status": "ok",
            "result": result,
        },
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))