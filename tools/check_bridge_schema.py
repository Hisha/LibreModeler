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
        "mesh.boolean_union (default solver)",
        req(
            "mesh.boolean_union",
            {"scene_path": SCENE, "target_id": "h", "operand_ids": ["b1", "b2"]},
        ),
    ),
    (
        "mesh.boolean_difference (explicit fast solver)",
        req(
            "mesh.boolean_difference",
            {
                "scene_path": SCENE,
                "target_id": "h",
                "operand_ids": ["hole"],
                "solver": "fast",
            },
        ),
    ),
    (
        "mesh.boolean_intersect",
        req(
            "mesh.boolean_intersect",
            {"scene_path": SCENE, "target_id": "h", "operand_ids": ["c1"]},
        ),
    ),
    (
        "mesh.bevel (angle default)",
        req(
            "mesh.bevel",
            {"scene_path": SCENE, "object_id": "h", "width_m": 0.002, "segments": 2},
        ),
    ),
    (
        "mesh.bevel (none, explicit angle)",
        req(
            "mesh.bevel",
            {
                "scene_path": SCENE,
                "object_id": "h",
                "width_m": 0.005,
                "segments": 1,
                "limit_method": "none",
                "angle_radians": 0.7853981633974483,
            },
        ),
    ),
    (
        "mesh.array",
        req(
            "mesh.array",
            {
                "scene_path": SCENE,
                "object_id": "pin",
                "count": 4,
                "offset_m": [0.01, 0.0, 0.0],
            },
        ),
    ),
    (
        "object.apply_modifiers",
        req("object.apply_modifiers", {"scene_path": SCENE, "object_id": "h"}),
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
    (
        "material.assign (minimal: constants only, no images)",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {
                    "base_color": [0.8, 0.2, 0.1, 1.0],
                    "roughness": 0.4,
                    "metallic": 0.0,
                },
            },
        ),
    ),
    (
        "material.assign (all three image roles, explicit color spaces, checksum)",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "painted-steel",
                "intent": {
                    "base_color": [1.0, 1.0, 1.0, 1.0],
                    "roughness": 0.0,
                    "metallic": 1.0,
                    "base_color_image": {
                        "path": "/tmp/lm007-schema/textures/albedo.png",
                        "color_space": "srgb",
                        "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                    },
                    "roughness_image": {
                        "path": "/tmp/lm007-schema/textures/rough.png",
                        "color_space": "non_color",
                    },
                    "normal_image": {
                        "path": "/tmp/lm007-schema/textures/normal.png",
                        "color_space": "non_color",
                    },
                },
            },
        ),
    ),
    (
        "material.assign (boundary values; alpha below 1 is legal intent)",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "glass",
                "intent": {
                    "base_color": [0.0, 0.0, 0.0, 0.25],
                    "roughness": 0.0,
                    "metallic": 1.0,
                },
            },
        ),
    ),
    (
        "mesh.uv_unwrap (LM-020 documented initial method)",
        req(
            "mesh.uv_unwrap",
            {"scene_path": SCENE, "object_id": "cube-1"},
        ),
    ),
    (
        "mesh.uv_validate (read-only UV validation)",
        req(
            "mesh.uv_validate",
            {"scene_path": SCENE, "object_id": "plane-1"},
        ),
    ),
    (
        "material.assign (require_uvs true: texture deliverable needs UVs)",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "painted-steel",
                "intent": {
                    "base_color": [1.0, 1.0, 1.0, 1.0],
                    "roughness": 0.0,
                    "metallic": 1.0,
                    "base_color_image": {
                        "path": "/tmp/lm007-schema/textures/albedo.png",
                        "color_space": "srgb",
                    },
                },
                "require_uvs": True,
            },
        ),
    ),
    (
        "asset.export (LM-021 minimal: new-path default, all tracked objects)",
        req(
            "asset.export",
            {
                "scene_path": SCENE,
                "format": "glb",
                "target_path": "/tmp/lm021-schema/out/scene.glb",
            },
        ),
    ),
    (
        "asset.export (LM-021 subset selection with authorized overwrite)",
        req(
            "asset.export",
            {
                "scene_path": SCENE,
                "format": "glb",
                "target_path": "/tmp/lm021-schema/out/scene.glb",
                "object_ids": ["cube-1", "plane-1"],
                "overwrite": True,
            },
        ),
    ),
    (
        "asset.reimport (LM-021 isolated workspace: no scene path)",
        req(
            "asset.reimport",
            {"glb_path": "/tmp/lm021-schema/out/scene.glb"},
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
        "boolean empty operand_ids",
        req(
            "mesh.boolean_union",
            {"scene_path": SCENE, "target_id": "h", "operand_ids": []},
        ),
    ),
    (
        "boolean duplicate operand_ids",
        req(
            "mesh.boolean_difference",
            {"scene_path": SCENE, "target_id": "h", "operand_ids": ["a", "a"]},
        ),
    ),
    # (target_id appearing inside operand_ids is a cross-field rule the
    # schema cannot express; the Rust builder and the bridge enforce it,
    # as for object.join.)
    (
        "boolean unknown solver",
        req(
            "mesh.boolean_union",
            {
                "scene_path": SCENE,
                "target_id": "h",
                "operand_ids": ["a"],
                "solver": "quantum",
            },
        ),
    ),
    (
        "boolean unknown payload field",
        req(
            "mesh.boolean_union",
            {
                "scene_path": SCENE,
                "target_id": "h",
                "operand_ids": ["a"],
                "surprise": True,
            },
        ),
    ),
    (
        "bevel width zero",
        req(
            "mesh.bevel",
            {"scene_path": SCENE, "object_id": "h", "width_m": 0.0, "segments": 2},
        ),
    ),
    (
        "bevel segments zero",
        req(
            "mesh.bevel",
            {"scene_path": SCENE, "object_id": "h", "width_m": 0.002, "segments": 0},
        ),
    ),
    (
        "bevel unknown limit_method",
        req(
            "mesh.bevel",
            {
                "scene_path": SCENE,
                "object_id": "h",
                "width_m": 0.002,
                "segments": 2,
                "limit_method": "chamfer",
            },
        ),
    ),
    (
        "bevel negative angle",
        req(
            "mesh.bevel",
            {
                "scene_path": SCENE,
                "object_id": "h",
                "width_m": 0.002,
                "segments": 2,
                "angle_radians": -0.1,
            },
        ),
    ),
    (
        "array count zero",
        req(
            "mesh.array",
            {
                "scene_path": SCENE,
                "object_id": "pin",
                "count": 0,
                "offset_m": [0.01, 0.0, 0.0],
            },
        ),
    ),
    (
        "array offset with two components",
        req(
            "mesh.array",
            {"scene_path": SCENE, "object_id": "pin", "count": 2, "offset_m": [0.01, 0.0]},
        ),
    ),
    (
        "apply_modifiers without object_id",
        req("object.apply_modifiers", {"scene_path": SCENE}),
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
    (
        "material.assign without intent",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
            },
        ),
    ),
    (
        "material.assign intent without base_color",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {"roughness": 0.5, "metallic": 0.5},
            },
        ),
    ),
    (
        "material.assign base_color with three components",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {
                    "base_color": [1.0, 0.5, 0.0],
                    "roughness": 0.5,
                    "metallic": 0.5,
                },
            },
        ),
    ),
    (
        "material.assign base_color component above 1",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {
                    "base_color": [1.5, 0.0, 0.0, 1.0],
                    "roughness": 0.5,
                    "metallic": 0.5,
                },
            },
        ),
    ),
    (
        "material.assign roughness below 0",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {
                    "base_color": [0.5, 0.5, 0.5, 1.0],
                    "roughness": -0.1,
                    "metallic": 0.5,
                },
            },
        ),
    ),
    (
        "material.assign metallic above 1",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {
                    "base_color": [0.5, 0.5, 0.5, 1.0],
                    "roughness": 0.5,
                    "metallic": 1.0001,
                },
            },
        ),
    ),
    (
        "material.assign unknown intent field",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {
                    "base_color": [0.5, 0.5, 0.5, 1.0],
                    "roughness": 0.5,
                    "metallic": 0.5,
                    "sheen": 0.1,
                },
            },
        ),
    ),
    (
        "material.assign image without color_space (explicit is required)",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {
                    "base_color": [0.5, 0.5, 0.5, 1.0],
                    "roughness": 0.5,
                    "metallic": 0.5,
                    "base_color_image": {"path": "/tmp/lm007-schema/textures/albedo.png"},
                },
            },
        ),
    ),
    (
        "material.assign image with unknown color_space token",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {
                    "base_color": [0.5, 0.5, 0.5, 1.0],
                    "roughness": 0.5,
                    "metallic": 0.5,
                    "normal_image": {
                        "path": "/tmp/lm007-schema/textures/normal.png",
                        "color_space": "linear",
                    },
                },
            },
        ),
    ),
    (
        "material.assign image with malformed sha256",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {
                    "base_color": [0.5, 0.5, 0.5, 1.0],
                    "roughness": 0.5,
                    "metallic": 0.5,
                    "base_color_image": {
                        "path": "/tmp/lm007-schema/textures/albedo.png",
                        "color_space": "srgb",
                        "sha256": "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855",
                    },
                },
            },
        ),
    ),
    (
        "material.assign unknown top-level field",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {
                    "base_color": [0.5, 0.5, 0.5, 1.0],
                    "roughness": 0.5,
                    "metallic": 0.5,
                },
                "revision_id": "rev-1",
            },
        ),
    ),
    (
        "mesh.uv_unwrap without object_id",
        req("mesh.uv_unwrap", {"scene_path": SCENE}),
    ),
    (
        "mesh.uv_unwrap unknown payload field (method is not a knob)",
        req(
            "mesh.uv_unwrap",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "method": "cube_project",
            },
        ),
    ),
    (
        "mesh.uv_validate unknown payload field",
        req(
            "mesh.uv_validate",
            {
                "scene_path": SCENE,
                "object_id": "plane-1",
                "angle_limit": 1.15253,
            },
        ),
    ),
    (
        "material.assign require_uvs not a boolean",
        req(
            "material.assign",
            {
                "scene_path": SCENE,
                "object_id": "cube-1",
                "material_id": "steel",
                "intent": {
                    "base_color": [0.5, 0.5, 0.5, 1.0],
                    "roughness": 0.5,
                    "metallic": 0.5,
                },
                "require_uvs": "yes",
            },
        ),
    ),
    (
        "asset.export untested format (only the tested set is accepted)",
        req(
            "asset.export",
            {
                "scene_path": SCENE,
                "format": "stl",
                "target_path": "/tmp/lm021-schema/out/scene.glb",
            },
        ),
    ),
    (
        "asset.export relative target path",
        req(
            "asset.export",
            {
                "scene_path": SCENE,
                "format": "glb",
                "target_path": "out/scene.glb",
            },
        ),
    ),
    (
        "asset.export target without the format extension",
        req(
            "asset.export",
            {
                "scene_path": SCENE,
                "format": "glb",
                "target_path": "/tmp/lm021-schema/out/scene.gltf",
            },
        ),
    ),
    (
        "asset.export missing target_path",
        req(
            "asset.export",
            {"scene_path": SCENE, "format": "glb"},
        ),
    ),
    (
        "asset.export empty object_ids",
        req(
            "asset.export",
            {
                "scene_path": SCENE,
                "format": "glb",
                "target_path": "/tmp/lm021-schema/out/scene.glb",
                "object_ids": [],
            },
        ),
    ),
    (
        "asset.export overwrite not a boolean",
        req(
            "asset.export",
            {
                "scene_path": SCENE,
                "format": "glb",
                "target_path": "/tmp/lm021-schema/out/scene.glb",
                "overwrite": "yes",
            },
        ),
    ),
    (
        "asset.export unknown payload field",
        req(
            "asset.export",
            {
                "scene_path": SCENE,
                "format": "glb",
                "target_path": "/tmp/lm021-schema/out/scene.glb",
                "compression": "draco",
            },
        ),
    ),
    (
        "asset.reimport missing glb_path",
        req("asset.reimport", {}),
    ),
    (
        "asset.reimport glb_path not an artifact",
        req(
            "asset.reimport",
            {"glb_path": "/tmp/lm021-schema/out/scene.stl"},
        ),
    ),
    (
        "asset.reimport scene path (isolation: the payload never names a scene)",
        req(
            "asset.reimport",
            {
                "glb_path": "/tmp/lm021-schema/out/scene.glb",
                "scene_path": SCENE,
            },
        ),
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
boolean_response = {
    "protocol_version": 1,
    "request_id": "req-4",
    "status": "ok",
    # LM-016 boolean result: the target keeps its id, the operands are
    # removed, and the applied modifier plus the topology change are
    # recorded (requirement: record modifier application and topology
    # changes).
    "result": {
        "operation": "mesh.boolean_difference",
        "target_id": "housing",
        "removed_operand_ids": ["hole"],
        "modifier": {
            "type": "BOOLEAN",
            "boolean_operation": "DIFFERENCE",
            "solver": "EXACT",
        },
        "topology": {
            "vertices_before": 24,
            "edges_before": 44,
            "faces_before": 22,
            "vertices_after": 56,
            "edges_after": 92,
            "faces_after": 38,
        },
        "scene_path": SCENE,
        "saved": True,
    },
}
numerical_failure_response = {
    "protocol_version": 1,
    "request_id": "req-5",
    "status": "error",
    # LM-016: difficult boolean input produced degenerate geometry; the
    # detail carries the numerical diagnostics and the scene was never
    # saved.
    "error": {
        "category": "numerical_failure",
        "detail": "mesh.boolean_union produced 6 non-finite coordinate "
        "component(s) on object 'housing'; the accepted revision was not saved",
    },
}
material_response = {
    "protocol_version": 1,
    "request_id": "req-7",
    "status": "ok",
    # LM-019 material result: the material datablock (tracked via
    # lm_material_id), the realized images with their explicit color
    # spaces and decoded dimensions, and any intent features the
    # realization does not cover. saved is true on success.
    "result": {
        "operation": "material.assign",
        "scene_path": SCENE,
        "scene_loaded": True,
        "object_id": "cube-1",
        "material_id": "painted-steel",
        "material_name": "painted-steel",
        "has_uv_map": True,
        "require_uvs": False,
        "images": [
            {
                "role": "base_color",
                "path": "/tmp/lm007-schema/textures/albedo.png",
                "color_space": "sRGB",
                "width_px": 64,
                "height_px": 64,
            },
            {
                "role": "normal",
                "path": "/tmp/lm007-schema/textures/normal.png",
                "color_space": "Non-Color",
                "width_px": 64,
                "height_px": 64,
            },
        ],
        "unsupported_features": [
            "base color alpha 0.500000 below 1: transparency not realized "
            "(material realized opaque)"
        ],
        "saved": True,
    },
}
uv_unwrap_response = {
    "protocol_version": 1,
    "request_id": "req-8",
    "status": "ok",
    # LM-020 unwrap result: the UV layer assignment (all layer names +
    # the active layer), the loop count, a deterministic coordinate
    # digest (same geometry + method reproduce the same digest across
    # processes), and the post-unwrap validation summary. saved is true
    # on success.
    "result": {
        "operation": "mesh.uv_unwrap",
        "scene_path": SCENE,
        "scene_loaded": True,
        "object_id": "cube-1",
        "uv_layers": ["UVMap"],
        "active_uv_layer": "UVMap",
        "loop_count": 24,
        "coordinates_sha256": "6471b3be" + "0" * 56,
        "validation": {
            "in_range": True,
            "out_of_range_loops": 0,
            "overlapping_face_pairs": 0,
            "overlap_examples": [],
            "bounds": {"u_min": 0.0, "u_max": 1.0, "v_min": 0.0, "v_max": 1.0},
        },
        "saved": True,
    },
}
uv_validate_response = {
    "protocol_version": 1,
    "request_id": "req-9",
    "status": "ok",
    # LM-020 validate result on a mesh without a UV layer: presence is
    # false, the layer-dependent fields are null/empty, and saved is
    # always false (read-only, like mesh.inspect).
    "result": {
        "operation": "mesh.uv_validate",
        "scene_path": SCENE,
        "scene_loaded": True,
        "object_id": "plane-1",
        "has_uv_layer": False,
        "uv_layers": [],
        "active_uv_layer": None,
        "loop_count": 0,
        "coordinates_sha256": None,
        "validation": {
            "in_range": None,
            "out_of_range_loops": 0,
            "overlapping_face_pairs": 0,
            "overlap_examples": [],
            "bounds": None,
        },
        "saved": False,
    },
}
asset_export_response = {
    "protocol_version": 1,
    "request_id": "req-12",
    "status": "ok",
    # LM-021 export result: container facts, unit facts, per-object
    # pre-export evidence and warnings; saved is always false (export
    # never writes the native scene, DESIGN.md 11.2).
    "result": {
        "operation": "asset.export",
        "scene_path": SCENE,
        "scene_loaded": True,
        "format": "glb",
        "target_path": "/tmp/lm021-schema/out/scene.glb",
        "byte_size": 1948,
        "sha256": "ab" * 32,
        "gltf_version": "2.0",
        "gltf_generator": "Khronos glTF Blender I/O v5.3.43",
        "gltf_counts": {"meshes": 1, "materials": 1, "images": 1, "nodes": 1},
        "scene_units": {
            "system": "METRIC",
            "scale_length": 1.0,
            "length_unit": "METERS",
        },
        "objects": [
            {
                "object_id": "cube-1",
                "name": "Cube",
                "vertex_count": 24,
                "face_count": 6,
                "loop_count": 24,
                "triangle_count": 12,
                "dimensions_m": [2.0, 2.0, 2.0],
                "uv_layers": ["UVMap"],
                "modifier_count": 0,
                "materials": [
                    {
                        "name": "painted-steel",
                        "base_color": [1.0, 1.0, 1.0, 1.0],
                        "roughness": 0.0,
                        "metallic": 1.0,
                        "images": [
                            {
                                "name": "albedo",
                                "source_path": "/tmp/lm007-schema/textures/albedo.png",
                                "colorspace": "sRGB",
                                "width_px": 4,
                                "height_px": 4,
                            }
                        ],
                    }
                ],
            }
        ],
        "warnings": [],
        "saved": False,
    },
}
asset_reimport_response = {
    "protocol_version": 1,
    "request_id": "req-13",
    "status": "ok",
    # LM-021 re-import result: isolation evidence (cleared startup
    # datablocks) plus per-object measurements; saved is always false.
    "result": {
        "operation": "asset.reimport",
        "glb_path": "/tmp/lm021-schema/out/scene.glb",
        "cleared_datablocks": {
            "objects": 3,
            "meshes": 1,
            "materials": 2,
            "images": 2,
        },
        "imported_object_count": 1,
        "objects": [
            {
                "name": "Cube",
                "vertex_count": 24,
                "edge_count": 36,
                "face_count": 12,
                "loop_count": 36,
                "triangle_count": 12,
                "dimensions_m": [2.0, 2.0, 2.0],
                "bounds_min_m": [-1.0, -1.0, -1.0],
                "bounds_max_m": [1.0, 1.0, 1.0],
                "uv_layers": ["UVMap"],
                "materials": [
                    {
                        "name": "painted-steel",
                        "base_color": [1.0, 1.0, 1.0, 1.0],
                        "roughness": 0.0,
                        "metallic": 1.0,
                        "images": [
                            {
                                "name": "albedo",
                                "colorspace": "sRGB",
                                "width_px": 4,
                                "height_px": 4,
                                "packed": True,
                            }
                        ],
                    }
                ],
            }
        ],
        "saved": False,
    },
}
capability_gap_response = {
    "protocol_version": 1,
    "request_id": "req-6",
    "status": "error",
    # LM-016: the running Blender build lacks the requested capability;
    # the launcher maps this to a missing-capability error.
    "error": {
        "category": "capability_gap",
        "detail": "boolean solver EXACT is not available in this Blender "
        "build (available: FAST)",
    },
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
    ("boolean ok response", boolean_response, True),
    ("material.assign ok response", material_response, True),
    ("mesh.uv_unwrap ok response", uv_unwrap_response, True),
    ("mesh.uv_validate ok response", uv_validate_response, True),
    ("asset.export ok response", asset_export_response, True),
    ("asset.reimport ok response", asset_reimport_response, True),
    ("error response", error_response, True),
    ("numerical_failure response", numerical_failure_response, True),
    ("capability_gap response", capability_gap_response, True),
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