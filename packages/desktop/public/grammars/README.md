# Tree-sitter grammars for Crab Desktop

The [language loader](../../src/lib/tree-sitter.ts) selects a WebAssembly
grammar by file extension. The symbol outline and breadcrumbs use the
parsed tree.

```text
app.ts → TypeScript grammar → syntax tree → symbols
```

## Match the loader paths

| Language | File in `packages/desktop/public/grammars/` |
| --- | --- |
| TypeScript and JavaScript | `tree-sitter-typescript.wasm` |
| Python | `tree-sitter-python.wasm` |
| Rust | `tree-sitter-rust.wasm` |
| Go | `tree-sitter-go.wasm` |
| Java | `tree-sitter-java.wasm` |

## Add a grammar

Use a prebuilt WASM file from the grammar's release or build from source
with `tree-sitter-cli`. For example, from a checkout of
[tree-sitter-typescript](https://github.com/tree-sitter/tree-sitter-typescript),
run the following with the CLI installed.

```sh
cd typescript
tree-sitter build --wasm
```

Copy the output into the directory above using the expected filename.
Open a TypeScript file with a named function in the desktop app and
check the symbol outline.
