"use client"

import { ShieldCheck, Check, Minus } from "lucide-react"
import { useState } from "react"

const groups = ["Analysts", "Model authors", "Release team"]
const grants = [
  { repo: "datasets/survey", read: [0, 1], push: [1] },
  { repo: "models/reef", read: [0, 1, 2], push: [1, 2] },
  { repo: "models/archive", read: [2], push: [] },
]

export function AuthPolicy() {
  const [group, setGroup] = useState(0)
  const [request, setRequest] = useState({
    repo: 0,
    operation: "push" as "read" | "push",
  })
  const target = grants[request.repo]
  const operation = request.operation === "read" ? "Fetch" : "Push"
  const granted = target[request.operation].includes(group)
  return (
    <figure className="night-panel overflow-hidden rounded-2xl border bg-card text-foreground shadow-xl shadow-sky-950/10">
      <figcaption className="flex flex-wrap items-center justify-between gap-2 border-b bg-white/5 px-5 py-4 text-sm sm:px-7">
        <span className="inline-flex items-center gap-2 font-semibold">
          <ShieldCheck className="text-primary" size={18} />
          Repository access
        </span>
        <span className="font-mono text-xs text-muted-foreground">
          Example policy
        </span>
      </figcaption>
      <div className="p-4 sm:p-6">
        <label className="flex items-center justify-between gap-3 text-sm">
          OIDC group
          <select
            className="min-w-0 cursor-pointer rounded-lg border bg-muted px-3 py-2 font-medium"
            value={group}
            onChange={(event) => setGroup(Number(event.target.value))}
          >
            {groups.map((name, i) => (
              <option key={name} value={i}>
                {name}
              </option>
            ))}
          </select>
        </label>
        <p className="mt-4 text-xs text-muted-foreground">
          Choose a permission to test an example request.
        </p>
        <table className="mt-2 w-full text-left text-xs sm:text-sm">
          <caption className="sr-only">
            Example permissions for {groups[group]}
          </caption>
          <thead className="text-muted-foreground">
            <tr>
              <th className="py-2 font-normal">Repository</th>
              <th className="text-center font-normal">Fetch</th>
              <th className="text-center font-normal">Push</th>
            </tr>
          </thead>
          <tbody>
            {grants.map(({ repo }, row) => (
              <tr key={repo} className="border-t">
                <th scope="row" className="py-3 font-mono font-normal">
                  {repo}
                </th>
                {(["read", "push"] as const).map((op) => {
                  const allowed = grants[row][op].includes(group)
                  const Icon = allowed ? Check : Minus
                  return (
                    <td key={op} className="py-1 text-center">
                      <button
                        type="button"
                        className="inline-flex min-h-10 w-full max-w-16 cursor-pointer items-center justify-center rounded-lg border border-transparent hover:bg-muted aria-pressed:border-primary aria-pressed:bg-primary-muted"
                        aria-label={`${op === "read" ? "Fetch" : "Push"} ${repo}, ${allowed ? "allowed" : "no grant"}`}
                        aria-pressed={
                          request.repo === row && request.operation === op
                        }
                        onClick={() => setRequest({ repo: row, operation: op })}
                      >
                        <Icon
                          size={18}
                          className={
                            allowed ? "text-primary" : "text-muted-foreground"
                          }
                          aria-hidden="true"
                        />
                      </button>
                    </td>
                  )
                })}
              </tr>
            ))}
          </tbody>
        </table>
        <div
          className="mt-2 border-t pt-4 text-sm leading-6 text-muted-foreground"
          aria-live="polite"
        >
          <p
            className="mb-1 flex flex-wrap items-center gap-x-2 font-semibold text-primary data-[denied=true]:text-(--signal)"
            data-denied={!granted}
          >
            {operation} {granted ? "allowed" : "denied"}{" "}
            <code className="font-normal text-foreground">{target.repo}</code>
          </p>
          {
            [
              "Analysts can fetch the survey and the current model. This group has no push grant.",
              "Model authors can propose changes to the survey and the model. The archive stays outside their grant.",
              "The release team can push a new model and fetch archived weights. The survey stays outside their grant.",
            ][group]
          }
        </div>
      </div>
    </figure>
  )
}
