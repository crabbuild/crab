from urllib.parse import urlsplit

from datasets import load_dataset

# Crab already selected the split. Hugging Face names these files "train".
storage_options = {urlsplit(files[0]).scheme: {"headers": headers}}
data = load_dataset("parquet", data_files=files, split="train", storage_options=storage_options, streaming=False)
