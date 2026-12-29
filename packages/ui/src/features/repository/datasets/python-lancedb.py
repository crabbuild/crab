import json
from pathlib import Path

import fsspec
import lancedb
import pyarrow as pa
import pyarrow.parquet as pq

# Choose a new local directory for each import. Never replace a previous copy.
destination = Path("crab-lancedb")
destination.mkdir(mode=0o700)
db = lancedb.connect(destination)
http = fsspec.filesystem(
    "http", headers=headers, allow_redirects=False, skip_instance_cache=True
)


def batches(first):
    yield from first.iter_batches(batch_size=4096)
    for url in files[1:]:
        with http.open(url, "rb") as source:
            shard = pq.ParquetFile(source)
            if shard.schema_arrow != first.schema_arrow:
                raise ValueError("The Parquet shards have different schemas.")
            yield from shard.iter_batches(batch_size=4096)


with http.open(files[0], "rb") as source:
    first = pq.ParquetFile(source)
    table = db.create_table("data", data=batches(first), schema=first.schema_arrow)

selection = {key: params[key] for key in ("rev", "config", "split")}
with (destination / "source.json").open("x") as record:
    json.dump({"repository": repository, **selection}, record, indent=2)

table = db.open_table("data")
print(destination, table.count_rows(), "rows")

# Searching scans the table. Supply a query from the same embedding model.
vectors = {
    field.name: field.type.list_size
    for field in table.schema
    if pa.types.is_fixed_size_list(field.type) and field.type.value_type == pa.float32()
}
if vectors:
    print("Use similar(column, query) with these vector dimensions:", vectors)

    def similar(column, query):
        if column not in vectors or len(query) != vectors[column]:
            raise ValueError("Choose a listed column and its matching vector dimension.")
        return table.search(query, vector_column_name=column).limit(10).to_arrow()
