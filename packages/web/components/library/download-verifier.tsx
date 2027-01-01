"use client"

import { useState } from "react"
import { Download, Fingerprint } from "lucide-react"
import { cn } from "@/lib/utils"

// The sample includes its final newline, just like the downloaded file.
const expected =
  "f8c3893bb16edad472cd85530e72272864bb7b6132b3f7b1ef36959a4cf31576"
const options = [
  { label: "Reviewed", content: "weights=1,4,7\n" },
  { label: "Newer build", content: "weights=1,4,9\n" },
  { label: "Partial file", content: "weights=1,4" },
]

export function DownloadVerifier() {
  const [candidate, setCandidate] = useState(1)
  const [digest, setDigest] = useState("")
  const content = options[candidate].content
  const bytes = new TextEncoder().encode(content)
  async function verify() {
    setDigest("checking")
    try {
      const hash = await crypto.subtle.digest("SHA-256", bytes)
      setDigest(
        Array.from(new Uint8Array(hash), (byte) =>
          byte.toString(16).padStart(2, "0")
        ).join("")
      )
    } catch {
      setDigest("unavailable")
    }
  }
  return (
    <figure
      id="practice"
      className="not-prose my-6 overflow-hidden rounded-xl border bg-card text-sm"
    >
      <figcaption className="flex items-center gap-2 border-b bg-muted/60 px-5 py-4 font-semibold">
        <Fingerprint size={19} className="text-primary" /> weights.txt · sample
        Git LFS pointer
      </figcaption>
      <div className="p-5">
        <code className="block font-mono text-xs leading-6 break-all text-muted-foreground">
          oid sha256:
          <wbr />
          {expected}
          <br />
          size 14
        </code>
        <fieldset
          disabled={digest === "checking"}
          className="mt-5 flex flex-wrap gap-2 border-t pt-3"
        >
          <legend className="pr-2 text-xs font-medium">
            Choose a download
          </legend>
          {options.map(({ label }, i) => (
            <button
              key={label}
              type="button"
              onClick={() => {
                setCandidate(i)
                setDigest("")
              }}
              aria-pressed={candidate === i}
              className="min-h-10 cursor-pointer rounded-md border px-3 text-sm font-medium aria-pressed:border-primary aria-pressed:bg-primary-muted aria-pressed:text-primary"
            >
              {label}
            </button>
          ))}
        </fieldset>
        <div className="my-4 flex flex-wrap items-center justify-between gap-3 rounded-lg bg-muted p-3 font-mono text-xs sm:text-sm">
          <span>{content.replace("\n", "↵")}</span>
          <span>{bytes.length} bytes</span>
        </div>
        <div className="flex flex-wrap items-center gap-4">
          <button
            type="button"
            disabled={digest === "checking"}
            onClick={verify}
            className="min-h-11 cursor-pointer rounded-lg bg-foreground px-4 font-semibold text-background"
          >
            Verify bytes
          </button>
          <a
            href={
              "data:text/plain;charset=utf-8," + encodeURIComponent(content)
            }
            download="weights.txt"
            className="inline-flex min-h-10 items-center gap-2 font-medium text-primary hover:underline"
          >
            <Download size={15} /> Save sample
          </a>
        </div>
        <div role="status" className="mt-4 leading-6">
          {!digest ? (
            "Compare the size and SHA-256 with the reviewed pointer."
          ) : digest === "checking" ? (
            "Checking…"
          ) : digest === "unavailable" ? (
            "Browser hashing is unavailable. Save the sample and use the terminal steps below."
          ) : (
            <>
              <strong
                className={cn(
                  digest === expected
                    ? "text-emerald-700 dark:text-emerald-300"
                    : "text-orange-800 dark:text-orange-300"
                )}
              >
                {digest === expected
                  ? "Match. Size and digest agree."
                  : bytes.length === 14
                    ? "Wrong build. Same size, different digest."
                    : "Incomplete. Both size and digest differ."}
              </strong>
              <code className="mt-1 block font-mono text-xs break-all text-muted-foreground">
                {digest}
              </code>
            </>
          )}
        </div>
      </div>
    </figure>
  )
}
