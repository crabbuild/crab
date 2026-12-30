import { useId } from "react"
import { Box, ArrowDownToLine, ArrowUpFromLine } from "lucide-react"

export function Predictions({ correct }: { correct: number }) {
  const id = useId()
  return (
    <svg
      role="img"
      aria-label={
        correct +
        " correct and " +
        (1000 - correct) +
        " incorrect predictions out of 1,000"
      }
      viewBox="0 0 460 104"
      className="my-3 w-full"
    >
      <defs>
        <pattern id={id} patternUnits="userSpaceOnUse" width="4.6" height="10">
          <rect x=".6" y="1" width="3.4" height="8" rx=".8" fill="white" />
        </pattern>
        <mask id={id + "m"}>
          <rect width="460" height="100" fill={"url(#" + id + ")"} />
        </mask>
      </defs>
      <g mask={"url(#" + id + "m)"}>
        <rect width="460" height="100" fill="var(--wire)" />
        <path
          d={`M0 0H460V${Math.floor(correct / 100) * 10}H${(correct % 100) * 4.6}v10H0Z`}
          fill="var(--primary)"
        />
      </g>
    </svg>
  )
}

export function SchemaHistory({ updated }: { updated: boolean }) {
  return (
    <svg
      role="img"
      viewBox="0 0 390 104"
      className="w-full font-mono text-[14px]"
      aria-label={
        updated
          ? "Field 2 was renamed from count to sightings. Field 3, tide, is new."
          : "Snapshot 41 contains site and count."
      }
    >
      {["site", "count", "tide"].map((field, i) => (
        <g key={field} transform={`translate(0 ${i * 34 + 17})`}>
          {i < 2 && (
            <g>
              <rect
                width="131"
                height="28"
                y="-14"
                rx="5"
                fill="var(--muted)"
                stroke="var(--wire)"
              />
              <text x="10" y="5" fill="var(--foreground)">
                {i + 1} · {field}
              </text>
              <path
                d="M132 0h92m-6-5 6 5-6 5"
                stroke={updated ? "var(--primary)" : "var(--wire)"}
                fill="none"
                strokeDasharray={updated ? undefined : "4 4"}
              />
            </g>
          )}
          {(updated || i < 2) && (
            <g>
              <rect
                x="232"
                width="157"
                height="28"
                y="-14"
                rx="5"
                fill={updated && i ? "var(--primary-muted)" : "var(--muted)"}
                stroke={updated && i ? "var(--primary)" : "var(--wire)"}
              />
              <text
                x="242"
                y="5"
                fill={updated && i ? "var(--primary)" : "var(--foreground)"}
              >
                {i + 1} · {updated && i === 1 ? "sightings" : field}
              </text>
            </g>
          )}
          {i === 2 && updated && (
            <text x="182" y="5" fill="var(--primary)">
              + new
            </text>
          )}
        </g>
      ))}
    </svg>
  )
}

export function RegistryRoute({ format }: { format: string }) {
  return (
    <svg
      viewBox="0 0 360 92"
      role="img"
      aria-label={
        "Publish to the " + format + " registry, then download a version."
      }
      className="w-full font-mono text-[13px]"
    >
      <g fill="none" stroke="var(--primary)" strokeWidth="1.6">
        <path
          d="M58 44h70m-6-5 6 5-6 5M232 44h67m-6-5 6 5-6 5"
          strokeDasharray="5 3"
        />
        <ArrowUpFromLine x="19" y="29" size={27} />
        <ArrowDownToLine x="315" y="29" size={27} />
        {[10, 5, 0].map((y) => (
          <path
            key={y}
            d="M138 25l42-18 42 18v31l-42 18-42-18Z"
            transform={`translate(0 ${y})`}
            fill="var(--card)"
          />
        ))}
        <Box x="166" y="14" size="28" />
      </g>
      <text textAnchor="middle" x="180" y="55" fill="var(--primary)">
        {format}
      </text>
    </svg>
  )
}
