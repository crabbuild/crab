from urllib.parse import urlsplit

import requests
from datasets import load_dataset

# Dataset selection

files = []
with requests.Session() as session:
    session.auth = auth
    while True:
        response = session.get(
            f"{endpoint}/source", params=params, timeout=35, allow_redirects=False
        )
        if response.is_redirect:
            raise RuntimeError("Use the current Crab repository address.")
        response.raise_for_status()
        page = response.json()
        if page["commit"] != params["rev"]:
            raise RuntimeError("Crab returned a different dataset revision.")
        files.extend(f"{endpoint}/content/{path}" for path in page["files"])
        if page["next"] is None:
            break
        params.update(page["next"])

# Crab already selected the split. Hugging Face names these files "train".
storage_options = {urlsplit(endpoint).scheme: {"headers": headers}}
data = load_dataset("parquet", data_files=files, split="train", storage_options=storage_options, streaming=False)
