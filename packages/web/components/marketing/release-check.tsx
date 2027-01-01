"use client"

import { useState } from "react"
import {
  CircleCheck,
  FileArchive,
  RotateCcw,
  TriangleAlert,
} from "lucide-react"

const published = '{"model":"reef","version":"1.0.0"}'
const bytes = new TextEncoder().encode(published)

export function ReleaseCheck() {
  const [copy, setCopy] = useState(published)
  const received = new TextEncoder().encode(copy)
  const mismatch = bytes.findIndex((byte, i) => byte !== received[i])
  const same = mismatch === -1 && received.length === bytes.length
  const Icon = same ? CircleCheck : TriangleAlert
  return (
    <section className="site-width py-12 lg:py-20">
      <div className="grid items-center gap-8 lg:grid-cols-[.8fr_1.2fr] lg:gap-16">
        <div>
          <p className="section-kicker">Release check · Local example</p>
          <h2 className="section-heading">
            Would your build catch a one-byte change?
          </h2>
          <p className="mt-5 leading-7 text-muted-foreground">
            Two files can have the same name and size but contain different
            bytes. Edit the downloaded copy of this sample manifest. Your
            browser compares its UTF-8 bytes with the published version.
          </p>
          <p className="mt-4 leading-7 text-muted-foreground">
            If a real download differs, check the registry, version and file
            digest before shipping.
          </p>
        </div>
        <div className="night-panel overflow-hidden rounded-2xl border bg-card text-sm text-foreground shadow-lg shadow-sky-950/10">
          <p className="flex flex-wrap items-center gap-2 border-b bg-white/5 px-5 py-4 font-mono">
            <FileArchive size={18} className="text-primary" />
            release.json
            <span className="ml-auto text-xs text-muted-foreground">
              Generic · 1.0.0
            </span>
          </p>
          <div className="space-y-4 p-5 sm:p-7">
            <div>
              <p className="mb-2 flex justify-between text-muted-foreground">
                Published <span>{bytes.length} bytes</span>
              </p>
              <code className="break-all">{published}</code>
            </div>
            <label className="block">
              <span className="mb-2 flex justify-between text-muted-foreground">
                Downloaded copy <span>{received.length} bytes</span>
              </span>
              <textarea
                className="block w-full resize-y rounded-lg border bg-muted/60 p-3 font-mono break-all"
                rows={2}
                maxLength={256}
                spellCheck={false}
                value={copy}
                onChange={(e) => setCopy(e.target.value)}
              />
            </label>
            <div className="flex flex-wrap gap-4">
              <button
                type="button"
                onClick={() => setCopy(published.replace("1.0.0", "1.0.1"))}
                className="cursor-pointer rounded-lg bg-primary px-3 py-2 font-semibold text-primary-foreground hover:brightness-110"
              >
                Change one byte
              </button>
              <button
                type="button"
                onClick={() => setCopy(published)}
                className="flex cursor-pointer items-center gap-2 py-2 hover:text-primary"
              >
                <RotateCcw size={14} />
                Restore
              </button>
            </div>
            <p
              className="flex items-center gap-2 border-t pt-4 font-semibold text-primary data-[different=true]:text-(--signal)"
              data-different={!same}
              role="status"
            >
              <Icon className="shrink-0" size={18} />
              {same
                ? "Exact match. All bytes verified."
                : `Mismatch at byte ${mismatch < 0 ? bytes.length + 1 : mismatch + 1}. Check this release.`}
            </p>
          </div>
        </div>
      </div>
    </section>
  )
}
