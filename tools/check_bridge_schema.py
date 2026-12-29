#!/usr/bin/env python3
"""Validate schemas/blender-bridge-v1.schema.json and sample requests.

Checks:
1. The schema file itself is a valid JSON Schema (draft 2020-12).
2. A battery of sample protocol-v1 requests behaves as the contract says:
   well-formed requests validate, contract violations are rejected.
"""
import json
import sys
from pathlib import Path

import jsonschema

ROOT = Path(__file__).resolve().parent.parent
SCHEMA_PATH = ROOT / "schemas" / "blender-bridge-v1.schema.json"
schema = json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))

# 1. The schema itself must be a valid schema.
validator_cls = jsonschema.validators.validator_for(schema)
validator_cls.check_schema(schema)
print(f"schema {SCHEMA_PATH.name}: valid {validator_cls.__name__}")

validator = validator_cls(schema)

SCENE = "/tmp/lm007-schema/scene.blend"


def req(operation, payload=None, **overrides):
    request = {"protocol_version": 1, "request_id": "req-1", "operation": operation}
    if payload is not None:
        request["payload"] = payload
    request.update(overrides)
    return request


VALID = [
    ("health, no payload", req("health")),
    ("health, empty payload", req("health", {})),
    ("scene.describe", req("scene.describe", {"scene_path": SCENE})),
    (
        "mesh.create_cylinder",
        req(
            "mesh.create_cylinder",
            {
                "scene_path": SCENE,
                "object_id": "cyl-1",
                "radius_m": 0.5,
                "height_m": 2.0,
                "segments": 32,
            },
        ),
    ),
    (
        "mesh.create_cube",
        req(
            "mesh.create_cube",
            {"scene_path": SCENE, "object_id": "cube-1", "size_m": 1.0},
        ),
    ),
    (
        "mesh.create_sphere",
        req(
            "mesh.create_sphere",
            {
                "scene_path": SCENE,
                "object_id": "sph-1",
                "radius_m": 0.25,
                "segments": 16,
                "rings": 8,
            },
        ),
    ),
    (
        "mesh.create_fixture (open_plane)",
        req(
            "mesh.create_fixture",
            {
                "scene_path": SCENE,
                "object_id": "plane-1",
                "kind": "open_plane",
                "size_m": 2.0,
            },
        ),
    ),
    (
        "mesh.create_fixture (nonfinite_cube)",
        req(
            "mesh.create_fixture",
            {
                "scene_path": SCENE,
                "object_id": "nan-1",
                "kind": "nonfinite_cube",
                "size_m": 1.0,
            },
        ),
    ),
    (
        "mesh.inspect",
        req("mesh.inspect", {"scene_path": SCENE, "object_id": "cube-1"}),
    ),
    (
        "object.transform",
        req(
            "object.transform",
            {
                "scene_path": SCENE,
                "object_id": "cyl-1",
                "translation_m": [1.0, 2.0, 3.0],
                "rotation_radians": [0.0, 1.5707963267948966, 0.0],
                "scale": 2.0,
            },
        ),
    ),
    (
        "object.set_parent (keep-world default)",
        req(
            "object.set_parent",
            {"scene_path": SCENE, "child_id": "b", "parent_id": "a"},
        ),
    ),
    (
        "object.set_parent (explicit false)",
        req(
            "object.set_parent",
            {
                "scene_path": SCENE,
                "child_id": "b",
                "parent_id": "a",
                "keep_world_transform": False,
            },
        ),
    ),
    (
        "object.join",
        req(
            "object.join",
            {"scene_path": SCENE, "target_id": "c", "source_ids": ["a", "b"]},
        ),
    ),
    (
        "view.render (front, cpu)",
        req(
            "view.render",
            {
                "scene_path": SCENE,
                "view": "front",
                "output_path": "/tmp/lm007-schema/views/front.png",
                "width_px": 640,
                "height_px": 480,
                "device": "cpu",
            },
        ),
    ),
    (
        "view.render (perspective, gpu, boundary dims)",
        req(
            "view.render",
            {
                "scene_path": SCENE,
                "view": "perspective",
                "output_path": "/tmp/lm007-schema/views/persp.png",
                "width_px": 1,
                "height_px": 16384,
                "device": "gpu",
            },
        ),
    ),
    (
        "minimal sphere (segments=3, rings=2)",
        req(
            "mesh.create_sphere",
            {
                "scene_path": SCENE,
                "object_id": "sph-min",
                "radius_m": 0.1,
                "segments": 3,
                "rings": 2,
            },
        ),
    ),
]

INVALID = [
    (
        "protocol_version 2",
        req("health", protocol_version=2),
    ),
    ("unknown operation", req("mesh.extrude")),
    ("missing request_id", {"protocol_version": 1, "operation": "health"}),
    (
        "unknown top-level field",
        req("health", surprise=1),
    ),
    (
        "unknown payload field",
        req(
            "mesh.create_cube",
            {"scene_path": SCENE, "object_id": "c", "size_m": 1.0, "surprise": True},
        ),
    ),
    (
        "cylinder segments=2",
        req(
            "mesh.create_cylinder",
            {
                "scene_path": SCENE,
                "object_id": "c",
                "radius_m": 0.5,
                "height_m": 2.0,
                "segments": 2,
            },
        ),
    ),
    (
        "sphere rings=1",
        req(
            "mesh.create_sphere",
            {
                "scene_path": SCENE,
                "object_id": "c",
                "radius_m": 0.5,
                "segments": 16,
                "rings": 1,
            },
        ),
    ),
    (
        "unknown fixture kind",
        req(
            "mesh.create_fixture",
            {
                "scene_path": SCENE,
                "object_id": "c",
                "kind": "torus",
                "size_m": 1.0,
            },
        ),
    ),
    (
        "fixture without size_m",
        req(
            "mesh.create_fixture",
            {"scene_path": SCENE, "object_id": "c", "kind": "open_plane"},
        ),
    ),
    (
        "fixture size_m zero",
        req(
            "mesh.create_fixture",
            {
                "scene_path": SCENE,
                "object_id": "c",
                "kind": "open_plane",
                "size_m": 0.0,
            },
        ),
    ),
    (
        "inspect without object_id",
        req("mesh.inspect", {"scene_path": SCENE}),
    ),
    (
        "zero scale",
        req(
            "object.transform",
            {
                "scene_path": SCENE,
                "object_id": "c",
                "translation_m": [0.0, 0.0, 0.0],
                "rotation_radians": [0.0, 0.0, 0.0],
                "scale": 0.0,
            },
        ),
    ),
    (
        "negative radius",
        req(
            "mesh.create_cylinder",
            {
                "scene_path": SCENE,
                "object_id": "c",
                "radius_m": -1.0,
                "height_m": 2.0,
                "segments": 32,
            },
        ),
    ),
    (
        "empty source_ids",
        req(
            "object.join",
            {"scene_path": SCENE, "target_id": "c", "source_ids": []},
        ),
    ),
    (
        "duplicate source_ids",
        req(
            "object.join",
            {"scene_path": SCENE, "target_id": "c", "source_ids": ["a", "a"]},
        ),
    ),
    (
        "scene operation without payload",
        req("scene.describe"),
    ),
    (
        "empty object_id",
        req(
            "mesh.create_cube",
            {"scene_path": SCENE, "object_id": "", "size_m": 1.0},
        ),
    ),
    (
        "object_id with whitespace",
        req(
            "mesh.create_cube",
            {"scene_path": SCENE, "object_id": "two words", "size_m": 1.0},
        ),
    ),
    (
        "translation with two components",
        req(
            "object.transform",
            {
                "scene_path": SCENE,
                "object_id": "c",
                "translation_m": [0.0, 1.0],
                "rotation_radians": [0.0, 0.0, 0.0],
                "scale": 1.0,
            },
        ),
    ),
    (
        "boolean masquerading as number",
        req(
            "mesh.create_cube",
            {"scene_path": SCENE, "object_id": "c", "size_m": True},
        ),
    ),
    (
        "view.render unknown view",
        req(
            "view.render",
            {
                "scene_path": SCENE,
                "view": "diagonal",
                "output_path": "/tmp/lm007-schema/views/x.png",
                "width_px": 64,
                "height_px": 64,
                "device": "cpu",
            },
        ),
    ),
    (
        "view.render non-png output",
        req(
            "view.render",
            {
                "scene_path": SCENE,
                "view": "front",
                "output_path": "/tmp/lm007-schema/views/x.jpg",
                "width_px": 64,
                "height_px": 64,
                "device": "cpu",
            },
        ),
    ),
    (
        "view.render zero width",
        req(
            "view.render",
            {
                "scene_path": SCENE,
                "view": "front",
                "output_path": "/tmp/lm007-schema/views/x.png",
                "width_px": 0,
                "height_px": 64,
                "device": "cpu",
            },
        ),
    ),
    (
        "view.render oversize height",
        req(
            "view.render",
            {
                "scene_path": SCENE,
                "view": "front",
                "output_path": "/tmp/lm007-schema/views/x.png",
                "width_px": 64,
                "height_px": 16385,
                "device": "cpu",
            },
        ),
    ),
    (
        "view.render unknown device",
        req(
            "view.render",
            {
                "scene_path": SCENE,
                "view": "front",
                "output_path": "/tmp/lm007-schema/views/x.png",
                "width_px": 64,
                "height_px": 64,
                "device": "cuda",
            },
        ),
    ),
    (
        "view.render without payload",
        req("view.render"),
    ),
]

failures = 0
for label, request in VALID:
    try:
        validator.validate(request)
        print(f"valid   : {label}")
    except jsonschema.ValidationError as error:
        failures += 1
        print(f"FAIL    : {label} rejected: {error.message}")

for label, request in INVALID:
    try:
        validator.validate(request)
        failures += 1
        print(f"FAIL    : {label} accepted but must be rejected")
    except jsonschema.ValidationError:
        print(f"invalid : {label} rejected as required")

# The response subschema must also validate a well-formed ok response and
# reject a malformed error object. Validate the subschema object directly:
# in draft 2020-12 a "$ref" sibling does not replace the enclosing schema's
# keywords, so wrapping the top-level schema would apply request rules too.
response_validator = validator_cls(schema["$defs"]["response"])
ok_response = {
    "protocol_version": 1,
    "request_id": "req-1",
    "status": "ok",
    "result": {"operation": "mesh.create_cube", "object_id": "c", "saved": True},
}
inspect_response = {
    "protocol_version": 1,
    "request_id": "req-2",
    "status": "ok",
    # The inspect result carries no dimensions: measurements come from
    # mesh.inspect (a NaN coordinate makes Blender's bounding box
    # undefined), and inspect never saves.
    "result": {
        "operation": "mesh.inspect",
        "scene_path": SCENE,
        "scene_loaded": True,
        "object_id": "c",
        "measurements": {
            "bounds_min_m": [-0.5, -0.5, -0.5],
            "bounds_max_m": [0.5, 0.5, 0.5],
            "vertex_count": 8,
            "edge_count": 12,
            "face_count": 6,
            "nonfinite_coordinate_count": 0,
            "boundary_edge_count": 0,
            "nonmanifold_edge_count": 0,
            "loose_edge_count": 0,
            "loose_vertex_count": 0,
            "connected_component_count": 1,
        },
        "saved": False,
    },
}
render_response = {
    "protocol_version": 1,
    "request_id": "req-3",
    "status": "ok",
    # The render result records camera pose, projection, framing,
    # settings and lighting; saved is always false (read-only). The
    # launcher additionally verifies the output PNG and records image and
    # revision hashes outside the protocol.
    "result": {
        "operation": "view.render",
        "scene_path": SCENE,
        "scene_loaded": True,
        "output_path": "/tmp/lm007-schema/views/front.png",
        "view": "front",
        "width_px": 640,
        "height_px": 480,
        "device": "cpu",
        "camera": {
            "location_m": [0.0, -2.732050807568877, 0.0],
            "rotation_radians": [1.5707963267948966, 0.0, 0.0],
            "projection": "orthographic",
            "ortho_scale_m": 1.25,
            "lens_mm": None,
            "sensor_width_mm": 36.0,
            "clip_start_m": 0.02732050807568877,
            "clip_end_m": 12.732050807568877,
        },
        "framing": {
            "bounds_min_m": [-0.5, -0.5, -0.5],
            "bounds_max_m": [0.5, 0.5, 0.5],
            "center_m": [0.0, 0.0, 0.0],
            "bounding_radius_m": 0.8660254037844386,
            "camera_distance_m": 2.732050807568877,
        },
        "settings": {
            "engine": "CYCLES",
            "device": "CPU",
            "samples": 64,
            "seed": 0,
            "denoising": False,
            "resolution_x": 640,
            "resolution_y": 480,
            "resolution_percentage": 100,
            "film_transparent": True,
            "file_format": "PNG",
            "color_mode": "RGBA",
            "color_depth": "8",
        },
        "lighting": {
            "sun_energy": 3.0,
            "sun_rotation_radians": [0.8726646259971648, 0.0, 0.5235987755982988],
        },
        "saved": False,
    },
}
error_response = {
    "protocol_version": 1,
    "request_id": "req-1",
    "status": "error",
    "error": {"category": "invalid_input", "detail": "object_id 'c' already exists"},
}
bad_response = {
    "protocol_version": 1,
    "request_id": "req-1",
    "status": "error",
    "error": {"category": "weird", "detail": "x"},
}
for label, response, should_pass in [
    ("ok response", ok_response, True),
    ("inspect ok response", inspect_response, True),
    ("view.render ok response", render_response, True),
    ("error response", error_response, True),
    ("error with unknown category", bad_response, False),
]:
    try:
        response_validator.validate(response)
        outcome = "accepted"
        passed = should_pass
    except jsonschema.ValidationError:
        outcome = "rejected"
        passed = not should_pass
    if not passed:
        failures += 1
    print(f"response: {label} {outcome} ({'as required' if passed else 'UNEXPECTED'})")

if failures:
    print(f"SCHEMA CHECK FAILED: {failures} problem(s)")
    sys.exit(1)
print("SCHEMA CHECK PASSED")