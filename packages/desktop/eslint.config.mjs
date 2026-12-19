import parser from "@typescript-eslint/parser";
import ts from "@typescript-eslint/eslint-plugin";
import hooks from "eslint-plugin-react-hooks";

const rules = {
  "no-dupe-keys": "error",
  "no-unreachable": "error",
  "no-duplicate-case": "error",
  "no-constant-condition": "error",
  "no-unsafe-finally": "error",
  "no-async-promise-executor": "error",
};
export default [
  { files: ["**/*.mjs", "**/*.js"], rules: { ...rules, "no-unused-vars": "error" } },
  { files: ["**/*.ts", "**/*.tsx"], languageOptions: { parser },
    plugins: { "@typescript-eslint": ts, "react-hooks": hooks }, rules },
];
