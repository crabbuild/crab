import { Boxes, Database, FileCode2, GitMerge } from "lucide-react"
import styles from "./wave.module.css"

const files = [
  {
    x: 96,
    y: 282,
    label: "train.py",
    icon: FileCode2,
    width: 126,
    offset: -76,
    color: "var(--main)",
  },
  {
    x: 257,
    y: 338,
    label: "data.parquet",
    icon: Database,
    width: 166,
    offset: 76,
    color: "var(--branch)",
  },
  {
    x: 409,
    y: 164,
    label: "model.safetensors",
    icon: Boxes,
    width: 218,
    offset: -76,
    color: "var(--main)",
  },
]

const main = "M96 282C203 282 288 164 409 164C477 164 493 183 547 204"
const branch = "M96 282C163 282 176 338 257 338C402 338 443 204 547 204"
const merged = "M547 204C601 225 755 318 970 206"

export function RepositoryWave() {
  return (
    <svg
      viewBox="0 0 600 540"
      className={styles.wave}
      role="img"
      aria-label="A Git merge brings together code in train.py, a dataset in data.parquet and model weights in model.safetensors."
    >
      <defs>
        <linearGradient
          id="wave-history"
          gradientUnits="userSpaceOnUse"
          x1="-24"
          x2="970"
        >
          <stop stopColor="var(--main)" stopOpacity="0" />
          <stop offset=".05" stopColor="var(--main)" />
          <stop offset=".63" stopColor="var(--main)" />
          <stop offset="1" stopColor="var(--main)" stopOpacity="0" />
        </linearGradient>
      </defs>
      <g fill="none" strokeWidth="3" stroke="url(#wave-history)">
        <path d="M-65 501C-8 457 10 376 26 345S55 282 96 282" />
        <path d={main} />
        <path d={merged} />
        <path d={branch} stroke="var(--background)" strokeWidth="7" />
        <path d={branch} stroke="var(--branch)" />
      </g>
      {[main, branch, merged].map((path) => (
        <g
          key={path}
          className={path === merged ? styles.outgoing : styles.pulse}
          style={{ offsetPath: `path("${path}")` }}
          fill={path === branch ? "var(--branch)" : "var(--main)"}
        >
          <circle r="10" opacity=".18" />
          <circle r="4.5" stroke="var(--background)" strokeWidth="1.5" />
        </g>
      ))}
      <g fill="var(--background)" stroke="var(--main)" strokeWidth="3">
        <circle cx="26" cy="345" r="5" />
        <circle cx="247" cy="223" r="5" />
      </g>
      {files.map(({ x, y, label, icon: Icon, width, offset, color }) => (
        <g key={label} transform={`translate(${x} ${y})`}>
          <g className="max-[24rem]:scale-140 min-[24rem]:max-[30rem]:scale-130 min-[54rem]:max-lg:scale-115">
            <line
              y2={offset}
              stroke="var(--muted-foreground)"
              strokeDasharray="3 4"
              strokeWidth="1.25"
            />
            <g transform={`translate(${-width / 2} ${offset - 20})`}>
              <rect
                className="drop-shadow-sm"
                width={width}
                height="40"
                rx="7"
                fill="var(--background)"
                stroke="var(--border)"
              />
              <Icon x="13" y="10" size="19" className="text-primary" />
              <text
                x="40"
                y="25"
                className="fill-foreground font-mono text-[16px] font-medium"
              >
                {label}
              </text>
            </g>
          </g>
          <circle r="17" fill={color} opacity=".14" />
          <circle
            r="9"
            fill="var(--background)"
            stroke={color}
            strokeWidth="4"
          />
        </g>
      ))}
      <g transform="translate(547 204)">
        <circle className={styles.merge} r="25" fill="var(--main)" />
        <circle
          r="23"
          fill="var(--main)"
          stroke="var(--background)"
          strokeWidth="4"
        />
        <GitMerge x="-11" y="-11" size="22" className="text-background" />
      </g>
    </svg>
  )
}
