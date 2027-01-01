import type { ComponentProps } from "react"
import type { WorkflowExample } from "@/components/marketing/workflow-example"
import type { Product } from "@/lib/products"

export const examples = {
  models: {
    heading: "Reproduce a review.",
    href: "/docs/server/models#review-weights-over-git",
    action: "Review weights with Git LFS",
    setup:
      "Copy the full commit ID from a reviewed pull request. In a clean clone with Git LFS installed, replace COMMIT_SHA with that ID.",
    title: "Git LFS · local clone",
    code: "git switch --detach COMMIT_SHA\ngit lfs pull\ngit rev-parse HEAD\ngit lfs ls-files",
    check:
      "Match HEAD to the review and look for the weights in the file list. Load them with the configuration from that same commit.",
  },
  datasets: {
    heading: "Count the training rows.",
    href: "/docs/server/datasets/sql#run-a-query",
    action: "Run SQL in Data Studio",
    setup:
      "Choose a revision in Datasets. Open a Parquet file or a named training split, then run this query in the SQL workbench.",
    title: "Data Studio · DuckDB",
    code: "SELECT count(*) AS rows_in_snapshot\nFROM data;",
    check:
      "Share the count, SQL and commit link. A teammate can open the same split and check your number after the next import.",
  },
  tables: {
    heading: "Inspect a past snapshot.",
    href: "/docs/server/tables#run-sql-on-the-server",
    action: "Run SQL on the server",
    setup:
      "Choose a revision and a table, then pick a retained snapshot in History. With compute access, open SQL and select Run on server.",
    title: "Iceberg · SQL preview",
    code: "SELECT * FROM data LIMIT 100",
    check:
      "Expect up to 100 rows. Record the snapshot ID alongside the Git commit to identify both the table state and the catalog view.",
  },
  packages: {
    heading: "Check a release byte for byte.",
    href: "/docs/server/packages/generic#verify-a-release-from-a-second-client",
    action: "Verify a release from a second client",
    setup:
      "After publishing tool.tar.gz as version 1.0.0 to the generic releases registry, set CRAB_ORIGIN and CRAB_ORG. Supply a read token through CRAB_PKG_TOKEN.",
    title: "Generic registry · Bash",
    code: 'set -o pipefail\nurl="$CRAB_ORIGIN/pkg/$CRAB_ORG/releases/generic/tool/1.0.0/tool.tar.gz"\ncurl -fsS -H "Authorization: Bearer $CRAB_PKG_TOKEN" "$url" | cmp tool.tar.gz -',
    check:
      "A zero exit status means the downloaded archive matches the original file in your directory. Publish a new version if the build changes.",
  },
} satisfies Record<Product, ComponentProps<typeof WorkflowExample>>
