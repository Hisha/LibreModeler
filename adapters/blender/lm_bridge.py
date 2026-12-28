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

Protocol v1 — request (written by the launcher):

.. code-block:: json

    {"protocol_version": 1, "request_id": "<id>",
     "operation": "health", "payload": {}}

Protocol v1 — response (the structured result channel; Blender's own
stdout/stderr are diagnostics and are never protocol data):

.. code-block:: json

    {"protocol_version": 1, "request_id": "<id>", "status": "ok",
     "result": {"blender_version": "5.3.0", "blender_version_tuple": [5, 3, 0],
                "python_version": "3.11.0", "capabilities": ["health"]}}

or, on failure::

    {"protocol_version": 1, "request_id": "<id>", "status": "error",
     "error": {"category": "invalid_input", "detail": "..."}}

Exit codes: 0 when a response was written successfully (including a
structured ``error`` response the launcher will read), 1 for handled
failures, 2 for usage errors (bad argv). An uncaught exception would exit
0 by default in Blender, which is why the launcher always passes
``--python-exit-code 1``.
"""

import json
import os
import sys

PROTOCOL_VERSION = 1
SUPPORTED_OPERATIONS = ("health",)
MAX_DETAIL_LEN = 2000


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
        "capabilities": ["health"],
    }


def dispatch(operation, payload):
    if operation == "health":
        if payload is not None and not isinstance(payload, dict):
            raise ValueError("payload must be a JSON object when present")
        return health()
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