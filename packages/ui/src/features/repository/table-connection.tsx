import { GitCommitHorizontalIcon, KeyRoundIcon, PlugIcon } from "lucide-react";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Label } from "@/components/ui/label";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Link } from "@/components/navigation/link";
import { CopyButton } from "@/features/packages/copy-button";
import type { IcebergConnection } from "@/lib/contracts";
import { short } from "@/lib/format";

type Props = {
  connection: IcebergConnection;
  origin: string;
  account: boolean;
  commit?: string | null;
  table?: string;
  snapshot?: string;
};

function examples(
  uri: string,
  warehouse: string,
  region: string,
  storage: string,
  table?: string,
  snapshot?: string,
) {
  // Quote every dynamic value as a Python string, including large snapshot IDs.
  const quote = JSON.stringify;
  const options = {
    type: "rest",
    uri,
    warehouse,
    "rest.signing-name": "execute-api",
    "rest.signing-region": region,
    "client.region": region,
    "s3.endpoint": storage,
    "s3.path-style-access": "true",
  };
  const python = `import os
from pyiceberg.catalog import load_catalog

catalog = load_catalog("crab", **{
    "client.access-key-id": os.environ["AWS_ACCESS_KEY_ID"],
    "client.secret-access-key": os.environ["AWS_SECRET_ACCESS_KEY"],
    "rest.sigv4-enabled": "true",
${Object.entries(options)
  .map(([key, value]) => `    ${quote(key)}: ${quote(value)},`)
  .join("\n")}
})
${
  table
    ? `table = catalog.load_table(${quote(table)})
print(table.scan(${snapshot ? `snapshot_id=int(${quote(snapshot)}), ` : ""}limit=10).to_arrow())`
    : "print(catalog.list_namespaces())"
}`;
  const sparkOptions = {
    ...options,
    "rest.auth.type": "sigv4",
    "rest.auth.sigv4.delegate-auth-type": "none",
    "io-impl": "org.apache.iceberg.aws.s3.S3FileIO",
  };
  const spark = `from pyspark.sql import SparkSession

options = ${JSON.stringify(sparkOptions, null, 4)}
builder = SparkSession.builder.appName("Crab Tables")
builder.config("spark.sql.catalog.crab", "org.apache.iceberg.spark.SparkCatalog")
for key, value in options.items():
    builder.config(f"spark.sql.catalog.crab.{key}", value)
spark = builder.getOrCreate()
${table ? `spark.read${snapshot ? `.option("snapshot-id", ${quote(snapshot)})` : ""}.table(${quote("crab." + table)}).show(10)` : 'spark.sql("SHOW NAMESPACES IN crab").show()'}`;
  return { PyIceberg: python, PySpark: spark };
}

export function TableConnection({
  connection,
  origin,
  account,
  commit,
  table,
  snapshot,
}: Props) {
  const [pinned, setPinned] = useState(!!snapshot);
  const uri = origin + "/api/iceberg";
  const { reference, region, s3_endpoint: storage } = connection;
  const warehouse =
    pinned && commit
      ? connection.warehouse.slice(0, -reference.length) + commit
      : connection.warehouse;
  const code =
    storage && examples(uri, warehouse, region, storage, table, snapshot);
  return (
    <Dialog>
      <DialogTrigger asChild>
        <Button variant="outline" aria-label="Connect" title="Connect">
          <PlugIcon />
          <span className="max-[375px]:hidden">Connect</span>
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[92dvh] grid-cols-1 gap-4 overflow-auto sm:max-w-2xl sm:p-6">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2 pr-6 text-lg font-semibold">
            <PlugIcon className="size-5 text-muted-foreground" />
            Connection settings
          </DialogTitle>
          <DialogDescription className="m-0 wrap-anywhere">
            {table ? (
              <>
                Read <strong className="text-foreground">{table}</strong>
                {snapshot && (
                  <>
                    {" "}
                    at snapshot <code>{snapshot}</code>
                  </>
                )}{" "}
                with an Iceberg client.
              </>
            ) : (
              "Browse this repository through the Iceberg REST catalog."
            )}
          </DialogDescription>
        </DialogHeader>
        {commit && reference !== commit && !snapshot && (
          <Label className="flex cursor-pointer items-center justify-between gap-2 rounded-lg border px-3 py-2.5">
            <span className="flex flex-wrap items-center gap-2">
              <GitCommitHorizontalIcon className="size-4 text-muted-foreground" />
              Pin to commit <code className="text-xs">{short(commit)}</code>
            </span>
            <Checkbox
              checked={pinned}
              onCheckedChange={(v) => setPinned(v === true)}
            />
          </Label>
        )}
        <Tabs defaultValue="Settings" className="min-w-0 gap-3">
          <TabsList className="w-full" aria-label="Connection format">
            {["Settings", "PyIceberg", "PySpark"].map((name) => (
              <TabsTrigger key={name} value={name}>
                {name}
              </TabsTrigger>
            ))}
          </TabsList>
          <TabsContent value="Settings">
            <dl className="divide-y rounded-lg border">
              {[
                ["REST catalog URI", uri],
                ["Warehouse", warehouse],
                ["S3 endpoint", storage],
                ["Signing region", region],
                ["Signing service", "execute-api"],
              ].map(([label, value]) => (
                <div
                  key={label}
                  className="grid min-w-0 grid-cols-[1fr_auto] items-center gap-x-3 gap-y-1 px-3 py-2 sm:grid-cols-[8rem_minmax(0,1fr)_auto]"
                >
                  <dt className="text-xs font-medium text-muted-foreground max-sm:col-span-2">
                    {label}
                  </dt>
                  <dd className="min-w-0 font-mono text-xs leading-5 wrap-anywhere">
                    {value || "Ask your server operator for the S3 endpoint."}
                  </dd>
                  {value && (
                    <dd>
                      <CopyButton
                        key={value}
                        size="icon-sm"
                        variant="ghost"
                        label={"Copy " + label}
                        value={value}
                      />
                    </dd>
                  )}
                </div>
              ))}
            </dl>
            <p className="mt-3 mb-0 text-xs text-muted-foreground">
              Use SigV4 signing and path-style S3 addressing.
            </p>
          </TabsContent>
          {(["PyIceberg", "PySpark"] as const).map((name) => (
            <TabsContent key={name} value={name} className="min-w-0">
              {code ? (
                <>
                  <p className="m-0 text-sm leading-5 wrap-anywhere text-muted-foreground">
                    {name === "PyIceberg"
                      ? "Install pyiceberg[pyarrow,rest-sigv4] and boto3."
                      : "Use Spark 4.0 with the matching Iceberg runtime and AWS bundle."}{" "}
                    Set <code>AWS_ACCESS_KEY_ID</code> and{" "}
                    <code>AWS_SECRET_ACCESS_KEY</code> to your Crab S3
                    credentials in the local environment.
                  </p>
                  <div className="mt-3 min-w-0 overflow-hidden rounded-lg border">
                    <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-muted px-3 py-2">
                      <span className="text-xs font-medium">
                        {table ? "Preview up to 10 rows" : "List namespaces"}
                      </span>
                      <CopyButton
                        key={warehouse}
                        value={code[name]}
                        label="Copy code"
                      />
                    </div>
                    <pre
                      className="m-0 max-h-[40dvh] overflow-auto p-3 text-xs leading-[18px] whitespace-pre-wrap wrap-anywhere sm:max-h-[50dvh]"
                      tabIndex={0}
                      aria-label={name + " example"}
                    >
                      <code>{code[name]}</code>
                    </pre>
                  </div>
                </>
              ) : (
                <p className="rounded-lg border p-4">
                  Ask your server operator to configure the S3 endpoint before
                  using this example.
                </p>
              )}
            </TabsContent>
          ))}
        </Tabs>
        {account && (
          <Link
            className="inline-flex w-fit items-center gap-2 font-medium"
            href="/-/settings/s3-keys"
          >
            <KeyRoundIcon className="size-4" />
            Manage S3 access keys
          </Link>
        )}
      </DialogContent>
    </Dialog>
  );
}
