"use client"

import { useState } from "react"
import { KeyRound, ShieldCheck } from "lucide-react"

const roles = ["Read", "Triage", "Moderate", "Write", "Maintain", "Admin"]
export function GitAccess() {
  const [role, setRole] = useState("Write")
  const [write, setWrite] = useState(false)
  const allowed = roles.indexOf(role) >= roles.indexOf("Write")
  const push = allowed && write
  return (
    <figure className="not-prose schematic @container my-7 rounded-2xl border bg-card p-4 sm:p-6">
      <figcaption className="font-semibold">
        Can this user push a topic branch?
      </figcaption>
      <p className="mt-1 text-sm leading-6 text-muted-foreground">
        Try an active session and repository token on an unprotected branch.
      </p>
      <div className="mt-5 grid gap-5 @min-[30rem]:grid-cols-[1fr_1.15fr]">
        <div className="space-y-4 text-sm">
          <label className="block">
            <span className="mb-2 flex items-center gap-2">
              <ShieldCheck size={16} />
              Current role
            </span>
            <select
              className="w-full rounded-lg border bg-background p-2.5"
              value={role}
              onChange={(e) => setRole(e.target.value)}
            >
              {roles.map((name) => (
                <option key={name}>{name}</option>
              ))}
            </select>
          </label>
          <fieldset>
            <legend className="mb-2 flex items-center gap-2">
              <KeyRound size={16} />
              Token scope
            </legend>
            <div className="flex gap-2">
              {["Read", "Write"].map((label, i) => (
                <button
                  type="button"
                  key={label}
                  className="guide-choice flex-1"
                  aria-pressed={write === !!i}
                  onClick={() => setWrite(!!i)}
                >
                  {label}
                </button>
              ))}
            </div>
          </fieldset>
        </div>
        <div className="rounded-xl bg-muted px-4 py-3" aria-live="polite">
          <svg
            viewBox="0 0 250 94"
            role="img"
            aria-label={"Write access by role " + allowed + ", token " + write}
            className="mx-auto w-full max-w-64 font-mono text-xs"
          >
            {["Role", "Token"].map((label, i) => (
              <g transform={`translate(0 ${i * 32 + 10})`} key={label}>
                <text x="1" y="15" fill="var(--muted-foreground)">
                  {label}
                </text>
                <rect
                  x="60"
                  y="0"
                  width="178"
                  height="21"
                  rx="4"
                  fill="var(--wire)"
                  fillOpacity=".25"
                />
                <rect
                  x="60"
                  y="0"
                  width={(i ? write : allowed) ? 178 : 89}
                  height="21"
                  rx="4"
                  fill="var(--primary)"
                />
              </g>
            ))}
            <path d="M149 5v65" stroke="var(--card)" strokeDasharray="3 3" />
            <g fill="var(--foreground)" textAnchor="middle">
              <text x="104" y="83">
                fetch
              </text>
              <text x="193" y="83">
                push
              </text>
            </g>
          </svg>
          <strong className="block text-sm">
            {push ? "Fetch and push" : "Fetch only"}
          </strong>
          <p className="mt-1 text-sm text-muted-foreground">
            {!allowed
              ? "The current role lacks Write access."
              : !write
                ? "The token limits this session to reads."
                : "Both the current role and token allow writes."}
          </p>
        </div>
      </div>
    </figure>
  )
}
