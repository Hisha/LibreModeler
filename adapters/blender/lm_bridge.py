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

Operations (LM-007, LM-008; DESIGN.md 7.2). Every scene operation takes a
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

import json
import math
import os
import sys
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
)
# Deterministic test-fixture generators (LM-008 acceptance criteria:
# "known closed, open and invalid mesh fixtures"). The closed fixture is
# the existing mesh.create_cube primitive; these two cover the open and
# invalid classes. They are fixture generators, not modeling operations.
FIXTURE_KINDS = ("open_plane", "nonfinite_cube")
MAX_DETAIL_LEN = 2000
# Mirrors libremodeler_core::id::MAX_ID_LEN (token rules are validated
# again here because the bridge is the operation authority).
MAX_ID_LEN = 128
OBJECT_ID_PROPERTY = "lm_object_id"


class InvalidInputError(ValueError):
    """Payload/semantic validation failure (reported as ``invalid_input``).

    Anything raised from a handler that is *not* this class is treated as
    a backend failure: the request was well-formed but the operation
    could not run.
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