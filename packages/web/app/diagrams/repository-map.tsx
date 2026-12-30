"use client"

import { useId, useState } from "react"
import Link from "next/link"
import {
  ArrowRight,
  Boxes,
  FileBox,
  GitBranch,
  MessagesSquare,
  Server,
} from "lucide-react"

const lanes = [
  {
    name: "Git",
    mark: "M370 12h88m-60 0 10-6h19",
    label: "Source & history",
    icon: GitBranch,
    input: "train.py",
    output: "Git objects",
    note: "A commit names the source tree and its parents. A branch can move, so share the commit ID to keep a review tied to one version.",
    href: "/docs/server/git",
    action: "Clone a repository",
  },
  {
    name: "Git LFS",
    mark: "M368 7h92v8h-92z",
    label: "Large objects",
    icon: FileBox,
    input: "model.bin",
    output: "LFS object",
    note: "Git keeps a small pointer with the file size and SHA-256. Git LFS uploads the matching object before Git publishes the commit.",
    href: "/docs/server/git#push-a-large-file",
    action: "Track a checkpoint",
  },
  {
    name: "Xet",
    label: "Reusable chunks",
    icon: Boxes,
    input: "train.parquet",
    output: "Packed chunks",
    note: "A native Crab pointer identifies the file. Xet splits its bytes into chunks, reuses matches and packs new chunks into objects. Reconstruction restores the file.",
    href: "/library/xet-protocol-deduplication",
    action: "See how chunks match",
  },
  {
    name: "Cellar",
    mark: "M378 7h72m-72 5h72m-72 5h41",
    label: "Collaboration",
    icon: MessagesSquare,
    input: "Review #12",
    output: "Repository Cell",
    note: "Crab checks access, then routes issues and reviews to a Cell by repository ID. Cellar persists its SQLite state. A review can change without creating a Git commit.",
    href: "/docs/server/architecture",
    action: "Explore the architecture",
  },
]

export function RepositoryMap({ compact = false }: { compact?: boolean }) {
  const [selected, setSelected] = useState(2)
  const id = useId()
  const current = lanes[selected]
  return (
    <section
      id="architecture"
      aria-labelledby={id}
      className={
        compact
          ? "not-prose my-6 grid gap-4"
          : "site-width grid items-center gap-9 py-14 lg:grid-cols-[1fr_1.24fr] lg:gap-16 lg:py-20"
      }
    >
      <div>
        {!compact && <p className="section-kicker">Inside Crab Server</p>}
        <h2 id={id} className={compact ? "sr-only" : "section-heading"}>
          Where does each change go?
        </h2>
        {!compact && (
          <p className="mt-4 max-w-lg leading-7 text-muted-foreground">
            Follow a file or a review through Crab Server. Git records the
            revision. Your object store holds the bytes.
          </p>
        )}
        <div
          role="group"
          aria-label="Follow a data path"
          className={
            compact
              ? "mb-4 grid grid-cols-2 gap-2 sm:grid-cols-4"
              : "my-6 grid grid-cols-2 gap-2"
          }
        >
          {lanes.map(({ name, icon: Icon, label }, index) => (
            <button
              type="button"
              key={name}
              aria-pressed={selected === index}
              onClick={() => setSelected(index)}
              className="cursor-pointer rounded-xl border px-3 py-3 text-left transition-colors hover:border-primary/60 aria-pressed:border-primary aria-pressed:bg-primary-muted sm:px-4"
            >
              <span className="flex items-center gap-2 font-semibold">
                <Icon className="text-primary" size={17} />
                {name}
              </span>
              <span className="mt-1 block text-xs text-muted-foreground sm:text-sm">
                {label}
              </span>
            </button>
          ))}
        </div>
        <div aria-live="polite">
          <p className="min-h-24 text-[.96rem] leading-6 text-muted-foreground">
            {current.note}
          </p>
          {!compact && (
            <Link
              href={current.href}
              prefetch={false}
              className="mt-4 inline-flex items-center gap-2 font-semibold text-primary hover:underline"
            >
              {current.action} <ArrowRight size={16} />
            </Link>
          )}
        </div>
      </div>
      <figure className="schematic overflow-hidden rounded-2xl border">
        <figcaption className="flex items-center gap-2 border-b bg-card px-5 py-4 font-mono text-xs">
          <Server size={16} className="text-primary" />
          team / reef
          <span className="ml-auto text-muted-foreground">
            Example repository
          </span>
        </figcaption>
        <svg
          viewBox="0 0 500 370"
          className="w-full"
          role="img"
          aria-label={`Crab Server routes ${current.input} through ${current.name} to ${current.output}. ${current.label}.`}
        >
          <defs>
            <pattern
              id={id + "grid"}
              width="16"
              height="16"
              patternUnits="userSpaceOnUse"
            >
              <circle cx="1" cy="1" r="1" fill="var(--wire)" />
            </pattern>
          </defs>
          <rect
            width="500"
            height="370"
            fill={`url(#${id}grid)`}
            opacity=".5"
          />
          <g
            fill="currentColor"
            fontSize="12"
            letterSpacing="1.6"
            fontFamily="var(--font-mono)"
            textAnchor="middle"
          >
            <text x="84" y="36">
              INPUT
            </text>
            <text x="249" y="36">
              CRAB SERVER
            </text>
            <text x="413" y="36">
              PERSISTENCE
            </text>
          </g>
          <rect
            x="192"
            y="54"
            width="114"
            height="298"
            rx="16"
            fill="var(--card)"
            stroke="var(--wire)"
          />
          {lanes.map(({ name, input, output, mark }, index) => {
            const active = index === selected
            const color = active ? "var(--primary)" : "var(--wire)"
            return (
              <g
                key={name}
                transform={`translate(0,${94 + index * 73})`}
                fontSize="14"
                textAnchor="middle"
              >
                <path
                  d="M144 0h212"
                  stroke={color}
                  strokeWidth={active ? 2 : 1.3}
                  strokeDasharray={active ? "5 4" : undefined}
                  className={active ? "flow-pulse" : undefined}
                />
                {[189, 339].map((x) => (
                  <path key={x} d={`M${x} 0l-6 -4v8z`} fill={color} />
                ))}
                <rect
                  x="16"
                  y="-22"
                  width="136"
                  height="44"
                  rx="9"
                  fill="var(--card)"
                  stroke={color}
                />
                <text
                  x="84"
                  y="5"
                  fill="var(--foreground)"
                  fontFamily="var(--font-mono)"
                >
                  {input}
                </text>
                <rect
                  x="201"
                  y="-22"
                  width="96"
                  height="44"
                  rx="8"
                  fill={active ? "var(--primary)" : "var(--muted)"}
                />
                <text
                  x="249"
                  y="5"
                  fontSize="16"
                  fontWeight="600"
                  fill={
                    active
                      ? "var(--primary-foreground)"
                      : "var(--muted-foreground)"
                  }
                >
                  {name}
                </text>
                <rect
                  x="346"
                  y="-26"
                  width="137"
                  height="52"
                  rx="9"
                  fill={active ? "var(--primary-muted)" : "var(--card)"}
                  stroke={color}
                />
                <text x="414" y="-3" fontWeight="600" fill="var(--foreground)">
                  {output}
                </text>
                {!mark ? (
                  Array.from({ length: 10 }, (_, n) => (
                    <rect
                      key={n}
                      x={359 + n * 11.3}
                      y="7"
                      width="8"
                      height="10"
                      rx="1.5"
                      fill={
                        n === 3 || n === 4 ? "var(--signal)" : "var(--primary)"
                      }
                      opacity={active ? 1 : 0.6}
                    />
                  ))
                ) : (
                  <path
                    d={mark}
                    stroke={color}
                    fill="none"
                    strokeWidth="2.3"
                    strokeLinecap="round"
                  />
                )}
              </g>
            )
          })}
        </svg>
        <p className="border-t bg-card px-5 py-4 text-sm leading-6 text-muted-foreground">
          Each row is a separate path. A file can use an LFS object or a native
          Crab pointer backed by Xet.
        </p>
      </figure>
    </section>
  )
}
