// The production export emits this module after the pre-build typecheck.
declare module "*/search-index.json" {
  const indexes: import("fumadocs-core/search/server").AdvancedIndex[]
  export default indexes
}
