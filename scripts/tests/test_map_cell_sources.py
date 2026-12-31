from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from scripts import map_cell_sources as inventory


class CellSourceMap(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        root = Path(directory.name)
        self.files = []
        override = patch.object(inventory, "ROOT", root)
        override.start()
        self.addCleanup(override.stop)

    def source(self, relative, text):
        path = Path(relative)
        self.files.append(path)
        file = inventory.ROOT / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text)

    def test_grouped_paths_count_importing_files_once_and_skip_visibility(self):
        self.source("cells/records.rs", "")
        self.source("cells/client.rs", """
            use crate::{api::{self, Foo}, cells::records::Encoder};
            pub(in crate::cells) fn run() { super::records::read(); }
        """)
        self.source("cells/client_tests.rs", "use crate::api::Foo;")
        self.assertEqual(list(inventory.imports(self.files))[1:], [
            ("cells/client", "api", 1, "cells/client.rs"),
            ("cells/client", "cells/records", 1, "cells/client.rs"),
        ])

    def test_slot_includes_class_and_kind_but_not_handler_name(self):
        for module in ("actions", "organization"):
            self.source(f"cells/{module}/mod.rs", f"""
                const CLASS: &str = "{module}";
                const NAMESPACE: &str = "{module.upper()}";
                impl Read for Lookup {{ const ID: u32 = 1; }}
                impl Mutation for Set {{ const ID: u32 = 1; }}
            """)
        self.assertEqual(len(list(inventory.operations(self.files))[1:]), 4)
        self.source("cells/action_logs.rs", "impl Read for Log { const ID: u32 = 1; }")
        with self.assertRaisesRegex(ValueError, "duplicate"):
            list(inventory.operations(self.files))
