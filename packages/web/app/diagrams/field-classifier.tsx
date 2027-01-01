"use client"

import { useState } from "react"

// The two lines use the weights from server/deploy/playground/build.cjs.
// evaluate.py assigns a tie to shore.
export function FieldClassifier() {
  const [shell, setShell] = useState(40)
  const [claw, setClaw] = useState(25)
  const baseline = 4 * claw > 3 * shell ? "fiddler" : "shore"
  const classifier = 2 * claw > shell ? "fiddler" : "shore"
  return (
    <figure className="night-panel rounded-2xl bg-card p-5 text-foreground sm:p-7">
      <figcaption className="flex flex-wrap items-center justify-between gap-2 font-semibold">
        Field classifier{" "}
        <span className="font-mono text-xs text-muted-foreground">
          2 × 2 · F32
        </span>
      </figcaption>
      <svg
        className="my-5 w-full"
        viewBox="0 0 360 182"
        role="img"
        aria-label={
          "At " +
          shell +
          " mm shell and " +
          claw +
          " mm claw, baseline predicts " +
          baseline +
          " and the revised model predicts " +
          classifier
        }
      >
        <g stroke="var(--border)">
          {[20, 30, 40, 50, 60].map((n) => (
            <path key={n} d={"M" + (7 * n - 94) + " 10v144"} />
          ))}
          {[4, 16, 28, 40].map((n) => (
            <path key={n} d={"M46 " + (170 - 4 * n) + "h280"} />
          ))}
        </g>
        <path
          fill="var(--primary)"
          fillOpacity=".12"
          d="M46 110L279.33 10H326V50L46 130Z"
        />
        <path
          fill="none"
          stroke="var(--signal)"
          strokeWidth="2"
          strokeDasharray="5 4"
          d="M46 110L279.33 10"
        />
        <path
          fill="none"
          stroke="var(--primary)"
          strokeWidth="2"
          d="M46 130L326 50"
        />
        <g fontSize="12" fill="var(--muted-foreground)" className="font-mono">
          <text x="21" y="15">
            40
          </text>
          <text x="25" y="157">
            4
          </text>
          <text x="19" y="100" transform="rotate(-90 19 100)">
            claw
          </text>
          <text x="40" y="174">
            20
          </text>
          <text x="165" y="174">
            shell
          </text>
          <text x="317" y="174">
            60
          </text>
          <text x="60" y="33">
            fiddler
          </text>
          <text x="270" y="139">
            shore
          </text>
        </g>
        <circle
          cx={shell * 7 - 94}
          cy={170 - claw * 4}
          r="6"
          stroke="var(--background)"
          strokeWidth="2"
          fill="var(--foreground)"
        />
      </svg>
      <div className="grid grid-cols-2 gap-5 text-sm">
        <label>
          Shell · {shell} mm
          <input
            className="mt-2 block w-full accent-primary"
            type="range"
            min={20}
            max={60}
            value={shell}
            onChange={(e) => setShell(e.target.valueAsNumber)}
          />
        </label>
        <label>
          Claw · {claw} mm
          <input
            className="mt-2 block w-full accent-primary"
            type="range"
            min={4}
            max={40}
            value={claw}
            onChange={(e) => setClaw(e.target.valueAsNumber)}
          />
        </label>
      </div>
      <div aria-live="polite" className="mt-5 grid grid-cols-2 gap-5 text-sm">
        <p className="border-t-2 border-dashed border-(--signal) pt-3">
          Baseline <strong className="block text-xl">{baseline}</strong>
        </p>
        <p className="border-t-2 border-primary pt-3">
          Revised <strong className="block text-xl">{classifier}</strong>
        </p>
      </div>
    </figure>
  )
}
