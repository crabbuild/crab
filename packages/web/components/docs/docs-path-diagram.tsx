import styles from "./docs-path-diagram.module.css"

type DocsPathTone = "git" | "data" | "control" | "store" | "safe" | "warning"

type DocsPathStep = {
  label: string
  detail: string
  tone: DocsPathTone
}

const TONE: Record<DocsPathTone, { fill: string; stroke: string }> = {
  git: {
    fill: "color-mix(in srgb, #f97316 10%, var(--card))",
    stroke: "#f97316",
  },
  data: {
    fill: "color-mix(in srgb, #06b6d4 10%, var(--card))",
    stroke: "#06b6d4",
  },
  control: {
    fill: "color-mix(in srgb, #8b5cf6 10%, var(--card))",
    stroke: "#8b5cf6",
  },
  store: {
    fill: "color-mix(in srgb, #0284c7 10%, var(--card))",
    stroke: "#0284c7",
  },
  safe: {
    fill: "color-mix(in srgb, #10b981 10%, var(--card))",
    stroke: "#10b981",
  },
  warning: {
    fill: "color-mix(in srgb, #f59e0b 10%, var(--card))",
    stroke: "#f59e0b",
  },
}

export function DocsPathDiagram({
  id,
  title,
  caption,
  steps,
}: {
  id: string
  title: string
  caption: string
  steps: DocsPathStep[]
}) {
  return (
    <figure
      id={id}
      className="not-prose my-8 rounded-xl border border-border bg-card"
    >
      <figcaption className="border-b border-border px-5 py-4">
        <span className="block text-sm font-semibold">{title}</span>
        <span className="mt-1 block text-sm text-muted-foreground">
          {caption}
        </span>
      </figcaption>
      <div className="@container p-5">
        <ol className={styles.path}>
          {steps.map(({ label, detail, tone }, index) => (
            <li
              key={label}
              className="relative flex flex-col justify-center rounded-lg border px-2 py-4 text-center text-sm wrap-anywhere"
              style={{
                backgroundColor: TONE[tone].fill,
                borderColor: TONE[tone].stroke,
              }}
            >
              <span className="font-semibold">{label}</span>
              <span className="mt-1 text-xs text-muted-foreground">
                {detail}
              </span>
              {index < steps.length - 1 && (
                <svg
                  aria-hidden="true"
                  width="36"
                  height="12"
                  viewBox="0 0 36 12"
                  className="absolute text-muted-foreground"
                >
                  <path d="M0 6H29" stroke="currentColor" strokeWidth="2" />
                  <path d="M25 0 36 6 25 12 27 6Z" fill="currentColor" />
                </svg>
              )}
            </li>
          ))}
        </ol>
      </div>
    </figure>
  )
}
