import requests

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
        for path in page["files"]:
            if not path.startswith(params["rev"] + "/"):
                raise RuntimeError("Crab returned a file from a different revision.")
            files.append(f"{endpoint}/content/{path}")
        if page["next"] is None:
            break
        params.update(page=page["next"]["page"], offset=page["next"]["offset"])
