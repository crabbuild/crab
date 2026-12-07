import type { ProjectFile } from "./python-project";

export const browserExamples: Record<string, ProjectFile> = {
  datasets: {
    path: "examples/hugging_face.py",
    source: `# Install datasets in Dependencies before running this file.
from datasets import Dataset

data = Dataset.from_list(rows)
data.with_format("pandas")[:5]`,
  },
  pandas: {
    path: "examples/use_pandas.py",
    source: `import pandas as pd

frame = pd.DataFrame(rows)
frame.head()`,
  },
  polars: {
    path: "examples/use_polars.py",
    source: `import polars as pl

frame = pl.DataFrame(rows, infer_schema_length=None, strict=False)
frame.head().to_dicts()`,
  },
  pyarrow: {
    path: "examples/use_pyarrow.py",
    source: `import pyarrow as pa

table = pa.Table.from_pylist(rows)
table.slice(0, 5).to_pylist()`,
  },
  numpy: {
    path: "examples/use_numpy.py",
    source: `import numpy as np

columns = list(dict.fromkeys(key for row in rows for key in row))
values = np.array([[row.get(key) for key in columns] for row in rows], dtype=object)
print("Columns:", columns)
values[:5].tolist()`,
  },
};
