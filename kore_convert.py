#!/usr/bin/env python3
"""kore-convert: any format <-> any format (csv/tsv/json/jsonl/parquet/
feather/orc/avro/xlsx/.kore/.hkore). Delegates to kore_mcp_server.kore_convert
so the CLI, MCP tool and `kore convert` share one verified converter."""
import json
import os
import sys

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "kore-python"))
import kore_mcp_server


def main(argv=None):
    args = list(sys.argv[1:] if argv is None else argv)
    if len(args) != 2:
        print("usage: kore_convert.py <src> <dst>  "
              "(csv/tsv/json/jsonl/parquet/feather/orc/avro/xlsx/.kore/.hkore)")
        return 2
    try:
        print(json.dumps(kore_mcp_server.kore_convert(args[0], args[1]), indent=2))
    except Exception as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
