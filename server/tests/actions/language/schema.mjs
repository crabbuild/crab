// The published ESM imports the two JSON schemas without import attributes.
import { registerHooks } from "node:module";
registerHooks({
  load(url, context, next) {
    if (/\/node_modules\/@actions\/workflow-parser\/dist\/(action|workflow)-v1\.0\.min\.json$/.test(url)) {
      return next(url, { ...context, importAttributes: { type: "json" } });
    }
    return next(url, context);
  }
});
