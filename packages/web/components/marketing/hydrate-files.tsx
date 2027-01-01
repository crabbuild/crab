"use client"

import { useState } from "react"
import { FolderOpen, Terminal } from "lucide-react"
import { DocsCodeBlock } from "@/components/docs/docs-code-block"

const files = [
  { path: "models/v2.bin", size: 4 },
  { path: "models/v1.bin", size: 8 },
  { path: "models/base.bin", size: 12 },
  { path: "models/archive.bin", size: 16 },
]
const total = files.reduce((sum, file) => sum + file.size, 0)

export function HydrateFiles() {
  const [selected, setSelected] = useState([files[0].path])
  const included = files.filter((file) => selected.includes(file.path))
  const size = included.reduce((sum, file) => sum + file.size, 0)
  return (
    <div className="rounded-2xl border bg-card p-4 shadow-sm sm:p-7">
      <fieldset>
        <legend className="flex items-center gap-2 font-semibold">
          <FolderOpen size={19} className="text-primary" /> Choose files to
          hydrate
        </legend>
        <div className="mt-4 divide-y border-y">
          {files.map(({ path, size }) => (
            <label
              key={path}
              className="flex cursor-pointer flex-wrap items-center gap-2 py-3 font-mono text-xs hover:text-primary sm:gap-3 sm:text-sm"
            >
              <input
                type="checkbox"
                checked={selected.includes(path)}
                className="size-4 cursor-pointer accent-primary"
                onChange={(event) =>
                  setSelected(
                    event.target.checked
                      ? [...selected, path]
                      : selected.filter((item) => item !== path)
                  )
                }
              />
              {path}
              <span className="ml-auto text-muted-foreground">{size} GiB</span>
            </label>
          ))}
        </div>
      </fieldset>
      <div className="mt-6 flex h-4 gap-1" aria-hidden="true">
        {files.map((file) => (
          <span
            key={file.path}
            style={{ flex: file.size }}
            className="rounded-sm bg-muted data-[selected=true]:bg-primary motion-safe:transition-colors"
            data-selected={selected.includes(file.path)}
          />
        ))}
      </div>
      <div
        className="my-3 flex flex-wrap items-baseline justify-between gap-2 text-sm text-muted-foreground"
        role="status"
      >
        <strong className="text-xl text-foreground">
          {size} of {total} GiB selected
        </strong>
        <span>{total - size} GiB skipped</span>
      </div>
      {size > 0 ? (
        <DocsCodeBlock
          title="Generated command"
          icon={<Terminal />}
          className="night-panel mb-0 text-foreground [&_button]:text-muted-foreground [&>div:first-child]:text-muted-foreground"
        >
          <pre className="px-4 leading-6 [overflow-wrap:anywhere] whitespace-pre-wrap">
            <code>
              crab hydrate {included.map((file) => file.path).join(" ")}
            </code>
          </pre>
        </DocsCodeBlock>
      ) : (
        <p className="rounded-xl bg-muted p-4 text-sm leading-6">
          All four files stay as pointers. Choose a file to build the command.
        </p>
      )}
    </div>
  )
}
