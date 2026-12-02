"""Exercise the real fixture launch fragment without running Docker or a server."""
import ast
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import Mock


class StoragePortTests(unittest.TestCase):
    @staticmethod
    def launch(mapping):
        path = Path(__file__).with_name("qualify_cellar_process.py")
        tree = ast.parse(path.read_text(), filename=str(path))
        setup = next(node for node in ast.walk(tree)
                     if isinstance(node, ast.Try) and any(
                         isinstance(child, ast.Assign) and any(
                             isinstance(target, ast.Name) and target.id == "storage_port"
                             for target in child.targets) for child in node.body))
        start = next(i for i, node in enumerate(setup.body) if isinstance(node, ast.Assign)
                     and isinstance(node.targets[0], ast.Name) and node.targets[0].id == "storage_port")
        end = next(i for i, node in enumerate(setup.body) if isinstance(node, ast.Assign)
                   and isinstance(node.targets[0], ast.Name) and node.targets[0].id == "env")
        command = Mock()
        namespace = {"port": lambda: 49173, "cmd": command, "name": "owned-fixture",
                     "storage_volume": "owned-data", "object_store_image": "pinned-image",
                     "subprocess": SimpleNamespace(check_output=Mock(return_value=mapping))}
        code = compile(ast.Module(body=setup.body[start:end], type_ignores=[]), str(path), "exec")
        exec(code, namespace)
        return namespace, command

    def test_explicit_host_port_reaches_docker_and_matches_its_mapping(self):
        namespace, command = self.launch("127.0.0.1:49173\n")
        arguments = command.call_args.args[0]
        self.assertEqual(arguments[arguments.index("--publish") + 1], "127.0.0.1:49173:9000")
        self.assertEqual(namespace["endpoint"], "http://127.0.0.1:49173")

    def test_missing_or_different_mapping_cannot_select_another_provider(self):
        for mapping in ["", "127.0.0.1:32768\n", "0.0.0.0:49173\n"]:
            with self.subTest(mapping=mapping), self.assertRaisesRegex(RuntimeError, "selected loopback port"):
                self.launch(mapping)


if __name__ == "__main__":
    unittest.main()
