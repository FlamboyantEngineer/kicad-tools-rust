#!/usr/bin/env python3
"""Writes src/live/schema.txt, the messages of KiCad's API, from kicad-python wheels.

kicad-python (https://gitlab.com/kicad/code/kicad-python) is KiCad's own Python binding, under the
MIT license. Its modules hold the compiled Protocol Buffers descriptors this script reads; it does
not run them. Needs `pip install protobuf`.

    python3 tools/api-schema.py <unpacked wheel> [<unpacked wheel> ...] > src/live/schema.txt

Name the wheel of the newest KiCad first. Later wheels only add what the earlier ones lack.
"""

import ast
import sys
from pathlib import Path

from google.protobuf import descriptor_pb2 as pb

# 4 of kicad-python's fields have another type in KiCad 11.0: found by reading a board from it.
CORRECTIONS = {
    "kiapi.board.types.PostMachiningProperties": {
        "size": "kiapi.common.types.Distance",
        "depth": "kiapi.common.types.Distance",
        "angle": "kiapi.common.types.Angle",
    },
    "kiapi.board.types.DrillChartColumn": {"align": "kiapi.common.types.HorizontalAlignment"},
}
# In the wheel of KiCad 10 only; KiCad 11 has others in their place.
GONE = {
    "kiapi.common.types.GeneratorInfo",
    "kiapi.common.types.GeneratorMetaInfo",
    "kiapi.common.types.GeneratorParameter",
    "kiapi.schematic.types.Line",
    "kiapi.schematic.types.Text",
}
SCALARS = {1: "double", 2: "float", 3: "int64", 4: "uint64", 5: "int32", 8: "bool", 9: "string",
           12: "bytes", 13: "uint32", 17: "sint32", 18: "sint64"}


def files(wheel):
    for path in sorted(Path(wheel, "kipy", "proto").rglob("*_pb2.py")):
        for node in ast.walk(ast.parse(path.read_text(encoding="utf-8"))):
            if isinstance(node, ast.Call) and getattr(node.func, "attr", "") == "AddSerializedFile":
                yield pb.FileDescriptorProto.FromString(node.args[0].value)


def main(wheels):
    messages, enums = {}, {}

    def enum(prefix, e):
        values = enums.setdefault(f"{prefix}.{e.name}", {})
        for v in e.value:
            if v.number not in values.values():
                values.setdefault(v.name, v.number)

    def message(prefix, m):
        name = f"{prefix}.{m.name}"
        if name in GONE:
            return
        is_map, fields = messages.setdefault(name, (m.options.map_entry, {}))
        for f in m.field:
            kind = f.type_name.lstrip(".") or SCALARS[f.type]
            kind = CORRECTIONS.get(name, {}).get(f.name, kind)
            real_oneof = f.HasField("oneof_index") and not f.proto3_optional
            flag = "*" if f.label == f.LABEL_REPEATED else "?" if f.proto3_optional else ""
            row = (f.name, flag, kind, m.oneof_decl[f.oneof_index].name if real_oneof else "")
            if f.name not in [r[0] for r in fields.values()]:
                fields.setdefault(f.number, row)
        for nested in m.nested_type:
            message(name, nested)
        for e in m.enum_type:
            enum(name, e)

    for wheel in wheels:
        for f in files(wheel):
            for m in f.message_type:
                message(f.package, m)
            for e in f.enum_type:
                enum(f.package, e)

    print("# KiCad's API messages, written by tools/api-schema.py from kicad-python (MIT, see THIRD-PARTY.md).")
    # One wheel uses an enumeration it does not define; its values stay numbers.
    known = {*messages, *enums, *SCALARS.values()}

    def short(name):
        if name not in known and not name.startswith("google."):
            return "int32"
        return name.removeprefix("kiapi.")

    print("# Names lack their first part, `kiapi.`.")
    print("# message|map <name>, then <number> [*repeated ?optional]<field> <type> [<oneof>]; enum <name>, then values.")
    for name, (is_map, fields) in sorted(messages.items()):
        print("map" if is_map else "message", short(name))
        for number, (field, flag, kind, oneof) in sorted(fields.items()):
            print(f"{number} {flag}{field} {short(kind)} {oneof}".rstrip())
    for name, values in sorted(enums.items()):
        print("enum", short(name))
        for value, number in sorted(values.items(), key=lambda v: v[1]):
            print(number, value)


if __name__ == "__main__":
    main(sys.argv[1:])
