// The value that GitHub documents: a digest of the digest of each file.
const { createHash } = require("crypto"), { readFileSync } = require("fs")
const total = createHash("sha256")
for (const file of ["package-lock.json", "packages/a/package-lock.json"])
  total.update(createHash("sha256").update(readFileSync(file)).digest())
const expected = total.digest("hex")
if (process.env.DIGEST !== expected) { console.error(expected, process.env.DIGEST); process.exit(1) }
