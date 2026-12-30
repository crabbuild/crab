"use client"

import Link from "next/link"
import { useId, useState } from "react"
import {
  ArrowUpRight,
  GitBranch,
  Users,
  Server,
  type LucideIcon,
} from "lucide-react"

const paths: {
  role: string
  icon: LucideIcon
  title: string
  links: [string, string][]
}[] = [
  {
    role: "Contributor",
    icon: GitBranch,
    title: "Make your first change",
    links: [
      ["Join a team", "access/sign-in"],
      ["Clone with Git", "git"],
      ["Open a pull request", "collaboration/pull-requests"],
    ],
  },
  {
    role: "Maintainer",
    icon: Users,
    title: "Set up a project",
    links: [
      ["Import history", "repositories/import"],
      ["Grant access", "access/teams"],
      ["Protect a branch", "access/branch-protection"],
    ],
  },
  {
    role: "Operator",
    icon: Server,
    title: "Run a team server",
    links: [
      ["Choose a deployment", "deployment"],
      ["Configure listeners", "operations/configuration"],
      ["Check readiness", "operations/health"],
    ],
  },
]

export function ServerPaths() {
  const [role, choose] = useState(0)
  const id = useId()
  const current = paths[role]
  return (
    <figure className="not-prose @container my-6 overflow-hidden rounded-2xl border bg-card">
      <div
        className="grid grid-cols-3 border-b"
        role="group"
        aria-label="Choose your role"
      >
        {paths.map(({ role: name, icon: Icon }, i) => (
          <button
            key={name}
            type="button"
            aria-pressed={role === i}
            onClick={() => choose(i)}
            className="flex min-h-12 flex-wrap items-center justify-center gap-1.5 border-b-2 border-transparent px-1 py-2 text-xs font-semibold text-muted-foreground hover:text-primary aria-pressed:border-primary aria-pressed:bg-primary-muted aria-pressed:text-primary sm:text-sm"
          >
            <Icon size={16} />
            {name}
          </button>
        ))}
      </div>
      <div className="grid items-stretch @min-[32rem]:grid-cols-2">
        <div className="night-panel grid place-items-center overflow-hidden bg-card">
          <svg
            role="img"
            aria-label={current.title + " through Crab Server"}
            viewBox="0 0 316 202"
            className="w-full max-w-96"
          >
            <defs>
              <pattern
                id={id}
                width="26"
                height="26"
                patternUnits="userSpaceOnUse"
              >
                <path
                  d="M0 4V0H4M26 22V26H22"
                  stroke="var(--wire)"
                  fill="none"
                />
              </pattern>
            </defs>
            <rect width="316" height="202" fill={"url(#" + id + ")"} />
            {Array.from({ length: 9 }, (_, i) => (
              <path
                key={i}
                d="M-42 33C15 31 46 55 23 82S5 150 68 130 140 169 114 225M190 -50Q169 21 233 26T303 93Q264 142 344 171"
                transform={"translate(" + i * 3 + " " + i * 5 + ")"}
                fill="none"
                stroke="var(--primary)"
                opacity=".17"
              />
            ))}
            {paths.map(({ role: name, icon: Icon }, i) => {
              const y = 40 + i * 60
              return (
                <g key={name} opacity={role === i ? 1 : 0.55}>
                  <path
                    d={`M74 ${y}C144 ${y} 119 100 190 100`}
                    strokeWidth={role === i ? 2.5 : 1.25}
                    stroke={role === i ? "var(--primary)" : "var(--wire)"}
                    fill="none"
                    strokeDasharray={role === i ? "6 4" : undefined}
                    className={role === i ? "flow-pulse" : undefined}
                  />
                  <circle
                    cx="62"
                    cy={y}
                    r="19"
                    fill={
                      role === i ? "var(--primary)" : "var(--primary-muted)"
                    }
                    stroke="var(--primary)"
                  />
                  <Icon
                    x="52"
                    y={y - 10}
                    size={20}
                    color={role === i ? "var(--card)" : "var(--primary)"}
                  />
                </g>
              )
            })}
            <g strokeLinejoin="round">
              {[1, 0].map((i) => (
                <g key={i} transform={"translate(0 " + i * 30 + ")"}>
                  <path
                    d="M164 74v23l57 29 57-29V74"
                    stroke="var(--primary)"
                    fill="var(--primary-muted)"
                  />
                  <path
                    d="M221 103v23l57-29V74"
                    fill="var(--primary)"
                    opacity=".35"
                  />
                  <path
                    d="M164 74l57-29 57 29-57 29z"
                    fill="var(--card)"
                    stroke="var(--primary)"
                  />
                  <path
                    d="M176 91l22 11"
                    stroke="var(--primary)"
                    strokeWidth="3"
                  />
                  <circle cx="265" cy="93" r="3.2" fill="var(--signal)" />
                </g>
              ))}
            </g>
            <text
              x="221"
              y="79"
              textAnchor="middle"
              fontSize="15"
              fontWeight="bold"
              fill="var(--primary)"
            >
              Crab
            </text>
          </svg>
        </div>
        <div aria-live="polite" className="px-5 py-4">
          <strong className="text-lg tracking-tight text-foreground">
            {current.title}
          </strong>
          <div className="mt-2 divide-y">
            {current.links.map(([name, path]) => (
              <Link
                href={"/docs/server/" + path}
                prefetch={false}
                key={path}
                className="flex items-center justify-between gap-2 py-2.5 text-sm font-medium text-primary hover:underline"
              >
                {name}
                <ArrowUpRight size={16} />
              </Link>
            ))}
          </div>
        </div>
      </div>
    </figure>
  )
}
