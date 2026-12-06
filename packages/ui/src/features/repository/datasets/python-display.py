"""Convert workbench display values to bounded, data-only browser outputs."""

import base64 as _crab_base64
import io as _crab_io
import json as _crab_json
import sys as _crab_display_sys
from reprlib import repr as _crab_repr

_crab_mimes = (
    "application/vnd.vegalite.v6+json",
    "application/vnd.vegalite.v5+json",
    "application/vnd.vegalite.v4+json",
    "application/vnd.vega.v6+json",
    "application/vnd.vega.v5+json",
    "image/svg+xml",
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "audio/wav",
    "audio/mpeg",
    "video/mp4",
    "video/webm",
    "application/pdf",
    "text/markdown",
    "text/html",
    "application/json",
    "text/plain",
)
_crab_rich_limit = 2_000_000
_crab_figures_displayed = set()


def _crab_limited_text(value, limit):
    return value if len(value) <= limit else value[:limit] + "…"


def _crab_cell(value):
    if value is None:
        return None
    return _crab_limited_text(value, 240) if isinstance(value, str) else _crab_repr(value)


def _crab_table(value):
    pandas = _crab_display_sys.modules.get("pandas")
    if pandas is not None and isinstance(value, pandas.DataFrame):
        index = value.index
        default_index = (
            isinstance(index, pandas.RangeIndex) and index.name is None and index.start == 0 and index.step == 1
        )
        levels = 0 if default_index else min(index.nlevels, 20)
        preview = value.iloc[:25, :20 - levels]
        headings = [
            name if name is not None else ("index" if levels == 1 else f"level_{i}")
            for i, name in enumerate(index.names[:levels])
        ]
        rows = []
        for key, *cells in preview.itertuples(name=None):
            index_cells = (key if index.nlevels > 1 else (key,))[:levels]
            rows.append([_crab_cell(cell) for cell in (*index_cells, *cells)])
        return {
            "columns": [_crab_limited_text(str(key), 120) for key in (*headings, *preview.columns)],
            "rows": rows,
            "total": len(value),
        }
    if not isinstance(value, (list, tuple)) or not value:
        return None
    preview = value[:25]
    if not all(isinstance(row, dict) for row in preview):
        return None
    columns = list(dict.fromkeys(key for row in preview for key in row if isinstance(key, str)))[:20]
    if columns:
        return {
            "columns": [_crab_limited_text(key, 120) for key in columns],
            "rows": [[_crab_cell(row.get(key)) for key in columns] for row in preview],
            "total": len(value),
        }


def _crab_figure(value):
    with _crab_io.BytesIO() as image:
        value.savefig(image, format="png", dpi=110)
        return _crab_base64.b64encode(image.getvalue()).decode("ascii")


def _crab_publish(bundle):
    for mime in _crab_mimes:
        value = bundle.get(mime)
        if value is None:
            continue
        if isinstance(value, bytes) and (mime.startswith(("image/", "audio/", "video/")) or mime == "application/pdf"):
            value = value.decode("utf-8") if mime == "image/svg+xml" else _crab_base64.b64encode(value).decode("ascii")
        if not isinstance(value, str):
            value = _crab_json.dumps(value, default=str)
        if len(value) <= _crab_rich_limit:
            _crab_emit(_crab_json.dumps({"kind": "mime", "mime": mime, "data": value}))
            return True
    return False


def _crab_display(*values, raw=False):
    """Display Python objects or a Jupyter-style MIME bundle in the Output pane."""
    for value in values:
        if value is None:
            continue
        if raw:
            if not isinstance(value, dict) or not _crab_publish(value):
                _crab_emit(_crab_json.dumps({"kind": "mime", "mime": "text/plain", "data": "No supported representation fits the output limit."}))
            continue
        if (table := _crab_table(value)) is not None:
            _crab_emit(_crab_json.dumps({"kind": "table", **table}))
            continue
        if type(value).__module__.startswith("matplotlib.") and hasattr(value, "savefig"):
            if _crab_publish({"image/png": _crab_figure(value)}):
                _crab_figures_displayed.add(id(value))
                continue
        formatter = getattr(value, "_repr_mimebundle_", None)
        if callable(formatter):
            try:
                bundle = formatter()
                if isinstance(bundle, tuple):
                    bundle = bundle[0]
                if isinstance(bundle, dict) and _crab_publish(bundle):
                    continue
            except Exception:
                # Optional rich representations can be unavailable in a worker.
                pass
        for method, mime in (
            ("_repr_svg_", "image/svg+xml"), ("_repr_png_", "image/png"),
            ("_repr_jpeg_", "image/jpeg"), ("_repr_markdown_", "text/markdown"),
            ("_repr_html_", "text/html"), ("_repr_json_", "application/json"),
        ):
            formatter = getattr(value, method, None)
            if not callable(formatter):
                continue
            try:
                content = formatter()
                if isinstance(content, tuple):
                    content = content[0]
                if _crab_publish({mime: content}):
                    break
            except Exception:
                pass
        else:
            text = value if isinstance(value, str) else _crab_repr(value)
            _crab_publish({"text/plain": _crab_limited_text(text, 16_000)})


def _crab_flush_figures():
    pyplot = _crab_display_sys.modules.get("matplotlib.pyplot")
    if pyplot is not None:
        for number in pyplot.get_fignums():
            figure = pyplot.figure(number)
            if id(figure) not in _crab_figures_displayed:
                _crab_display(figure)
            pyplot.close(figure)
    _crab_figures_displayed.clear()


display = _crab_display
