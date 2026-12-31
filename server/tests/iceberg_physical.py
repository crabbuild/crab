"""Generate distinct uncompressed inputs for the opt-in Iceberg physical scan."""

import argparse
import base64
import os
from pathlib import Path
import random
import shutil
import struct

import pyarrow as pa
import pyarrow.parquet as pq


def generate(directory, files):
    directory.mkdir(parents=True, exist_ok=False)
    if shutil.disk_usage(directory).free < (files * 270 + 16384) << 20:
        raise RuntimeError("Leave at least 16 GiB free after corpus generation")
    schema = pa.schema([
        pa.field("id", pa.int64(), nullable=False, metadata={"PARQUET:field_id": "1"}),
        pa.field("event", pa.string(), metadata={"PARQUET:field_id": "2"}),
    ])
    rows = 32768
    offsets = pa.py_buffer(struct.pack(f"<{rows + 1}i", *range(0, (rows + 1) * 512, 512)))
    for i in range(files):
        path = directory / f"part-{i:04}.parquet"
        rng = random.Random(i)
        with pq.ParquetWriter(path, schema, compression="NONE", use_dictionary=False) as writer:
            for group in range(16):
                first = (i * 16 + group) * rows
                data = pa.py_buffer(base64.b64encode(rng.randbytes(rows * 384)))
                events = pa.Array.from_buffers(pa.string(), rows, [None, offsets, data])
                batch = pa.record_batch([pa.array(range(first, first + rows)), events], schema=schema)
                writer.write_batch(batch)
        if path.stat().st_size < 256 << 20 or os.stat(path).st_blocks * 512 < 256 << 20:
            raise RuntimeError(f"Undersized or sparse input {path.name}")
        if i % 20 == 0:
            print(f"Wrote {i + 1} files", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--files", type=int, choices=range(1, 4097), metavar="1..4096", default=400)
    args = parser.parse_args()
    generate(args.directory, args.files)
