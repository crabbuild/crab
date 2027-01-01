import { readFile } from "node:fs/promises"
import { ImageResponse } from "next/og"

export async function createProductImage({
  name,
  headline,
}: {
  name: string
  headline: string
}) {
  const logo = await readFile("public/crab.optimized.svg", "base64")
  return new ImageResponse(
    <div
      style={{
        display: "flex",
        flexDirection: "column",
        alignItems: "flex-start",
        width: "100%",
        height: "100%",
        padding: "70px 80px",
        backgroundImage: "linear-gradient(145deg, #ffffff, #dff5ff)",
        color: "#0b223d",
      }}
    >
      <svg
        width="1200"
        height="630"
        style={{ position: "absolute", left: 0, top: 0 }}
        viewBox="0 0 1200 630"
      >
        {Array.from({ length: 48 }, (_, i) => (
          <path
            key={i}
            fill="none"
            stroke={i < 24 ? "#00a8cc" : "#0072ce"}
            opacity={0.24 + i / 88}
            strokeWidth="3"
            strokeDasharray="1 9"
            strokeLinecap="round"
            d={`M475 700 C 795 700 750 ${130 + i * 10} ${990 + i * 3} ${130 + i * 11} S1250 ${470 + i * 9} 1540 210`}
          />
        ))}
        <path
          d="M720 640 C804 593 833 557 857 506 S922 333 1050 333 H1210"
          fill="none"
          stroke="#12496e"
          strokeWidth="5"
        />
        <path
          d="M857 506 C940 408 993 476 1050 333"
          fill="none"
          stroke="#ed542a"
          strokeWidth="5"
        />
        {[
          [857, 506],
          [1050, 333],
        ].map(([cx, cy]) => (
          <circle
            key={cx}
            cx={cx}
            cy={cy}
            r="13"
            fill="white"
            stroke="#12496e"
            strokeWidth="6"
          />
        ))}
      </svg>
      <div
        style={{
          display: "flex",
          alignItems: "center",
          gap: 18,
          fontSize: 36,
          fontWeight: 700,
        }}
      >
        {/* ImageResponse embeds the local SVG from a data URL. */}
        {/* eslint-disable-next-line @next/next/no-img-element */}
        <img
          width="56"
          height="56"
          alt=""
          src={`data:image/svg+xml;base64,${logo}`}
        />
        {name.startsWith("Crab ") ? name : `Crab / ${name}`}
      </div>
      <div
        style={{
          display: "flex",
          width: 660,
          marginTop: 72,
          fontSize: 75,
          lineHeight: 1.04,
          fontWeight: 700,
          letterSpacing: -3,
        }}
      >
        {headline}
      </div>
      <div
        style={{
          display: "flex",
          marginTop: "auto",
          fontSize: 26,
          color: "#00668a",
        }}
      >
        crab.build
      </div>
    </div>,
    { width: 1200, height: 630 }
  )
}
