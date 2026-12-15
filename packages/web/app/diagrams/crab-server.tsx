import { Database, GitBranch, PanelsTopLeft, Terminal } from "lucide-react"

import { CRAB_LOGO_PATH } from "@/lib/metadata"

const endpoints = [
  {
    x: 91,
    y: 95,
    icon: GitBranch,
    color: "text-orange-600",
    label: "Git + LFS",
  },
  { x: 509, y: 95, icon: Terminal, color: "text-sky-700", label: "gh" },
  {
    x: 91,
    y: 327,
    icon: PanelsTopLeft,
    color: "text-violet-600",
    label: "Browser",
  },
  {
    x: 509,
    y: 327,
    icon: Database,
    color: "text-sky-700",
    label: "Object storage",
  },
]

export function CrabServerDiagram() {
  return (
    <svg
      viewBox="0 0 600 440"
      role="img"
      aria-label="Git, Git LFS, gh and browser clients connect to Crab Server. The server connects to object storage."
      className="w-full"
    >
      <defs>
        <pattern id="grid" width="18" height="18" patternUnits="userSpaceOnUse">
          <circle cx="1" cy="1" r="1" fill="var(--color-sky-500)" />
        </pattern>
        <radialGradient id="fade">
          <stop offset=".45" stopColor="white" />
          <stop offset="1" stopColor="white" stopOpacity="0" />
        </radialGradient>
        <mask id="edge">
          <rect width="600" height="440" fill="url(#fade)" />
        </mask>
        <linearGradient id="lid" x2=".8" y2="1">
          <stop stopColor="var(--color-sky-200)" />
          <stop offset=".55" stopColor="white" />
          <stop offset="1" stopColor="var(--color-sky-100)" />
        </linearGradient>
        <linearGradient id="front">
          <stop stopColor="var(--color-sky-600)" />
          <stop offset="1" stopColor="var(--color-sky-800)" />
        </linearGradient>
        <linearGradient id="side">
          <stop stopColor="var(--color-sky-950)" />
          <stop offset="1" stopColor="var(--color-sky-800)" />
        </linearGradient>
        <filter id="shadow" x="-50%" y="-50%" width="200%" height="220%">
          <feDropShadow
            dx="0"
            dy="9"
            stdDeviation="10"
            floodColor="var(--color-sky-800)"
            floodOpacity=".22"
          />
        </filter>
      </defs>
      <rect
        width="600"
        height="440"
        fill="url(#grid)"
        mask="url(#edge)"
        opacity=".45"
      />
      <g stroke="var(--color-sky-400)" strokeWidth="2" fill="none">
        <path
          d="M91 95v39l100 53m318-92v39l-100 53M91 327v-38l100-53m318 91v-38l-100-53"
          strokeDasharray="6 3"
        />
        {[125, 475].map((x) =>
          [152, 271].map((y) => (
            <circle key={y} cx={x} cy={y} r="4" fill="var(--background)" />
          ))
        )}
      </g>
      <g filter="url(#shadow)">
        {[266, 210, 154].map((y) => (
          <g key={y} transform={`translate(300 ${y})`}>
            <path
              d="M-146 0v33q0 7 9 12L-12 111q12 6 24 0l125-66q9-5 9-12V0Z"
              fill="url(#side)"
            />
            <path
              d="M-146 0v33q0 7 9 12L-12 111q6 3 12 3V55Z"
              fill="url(#front)"
            />
            <path
              d="M-138 -8 -12 -74q12-6 24 0L138-8q16 8 0 16L12 74q-12 6-24 0L-138 8q-16-8 0-16Z"
              fill={y === 154 ? "url(#lid)" : "var(--color-sky-400)"}
              stroke="var(--color-sky-300)"
              strokeWidth="2"
            />
            <g transform="matrix(1 .525 0 1 -129 23)">
              <rect
                width="112"
                height="15"
                rx="5"
                fill="var(--color-sky-950)"
              />
              <circle
                cx="10"
                cy="7.5"
                r="3.5"
                fill="var(--color-emerald-300)"
              />
              <circle cx="22" cy="7.5" r="3.5" fill="var(--color-sky-300)" />
              <path
                d="M44 7.5H102"
                stroke="var(--color-sky-700)"
                strokeWidth="4"
                strokeDasharray="3 3"
              />
            </g>
            <path
              transform="matrix(1 -.525 0 1 21 88)"
              d="M0 0H106"
              stroke="var(--color-sky-950)"
              strokeWidth="15"
              strokeDasharray="4 4"
            />
          </g>
        ))}
        <image
          href={CRAB_LOGO_PATH}
          width="132"
          height="132"
          transform="matrix(.82 .43 -.82 .43 300 97)"
          style={{ filter: "brightness(0)" }}
        />
      </g>
      {endpoints.map(({ x, y, icon: Icon, color, label }) => (
        <g key={label} transform={`translate(${x} ${y})`}>
          <rect
            x="-30"
            y="-30"
            width="60"
            height="60"
            rx="15"
            fill="white"
            stroke="var(--color-sky-200)"
            filter="url(#shadow)"
          />
          <Icon x="-15" y="-15" size={30} className={color} />
          <text
            textAnchor="middle"
            y={y < 200 ? -46 : 58}
            className="fill-foreground font-mono text-[19px] font-medium sm:text-base"
          >
            {label}
          </text>
        </g>
      ))}
    </svg>
  )
}
