export function Coastline() {
  return (
    <svg
      viewBox="0 0 1440 84"
      preserveAspectRatio="none"
      shapeRendering="crispEdges"
      aria-hidden="true"
      className="ml-auto block h-16 w-full min-w-[52rem] md:h-20"
    >
      <path
        fill="var(--haze)"
        d="M0 9h42v9h26v5h42v7h30v6h14v-7h49v-6h43v5h18v5h34v6h29v5h37v5h55v4h104v9H0Zm1440 4h-42v6h-21v7h-63v9h-33v6h-23v6h-82v6h-33v7h297Z"
      />
      <path
        fill="var(--cape)"
        d="M0 29h55v6h22v5h36v8h26v4h60v3h82v8H0Zm1440-2h-38v6h-25v3h-22v6h-30v4h-19v4h-22v4h-57v6h213Z"
      />
      <path fill="var(--tide)" d="M0 58h1440v26H0z" />
      <path
        fill="var(--foam)"
        d="M0 58h1440v2H0zm29 9h95v2H29zm138 9h52v2h-52zm60-13h61v2h-61zm93 8h175v2H320zm83-8h29v2h-29zm121 12h54v2h-54zm72-11h138v2H596zm109 12h74v2h-74zm123-9h47v2h-47zm106 6h120v2H934zm99-10h42v2h-42zm175 11h40v2h-40zm100-9h112v2h-112z"
      />
      <g transform="translate(1090 0)">
        <path
          fill="var(--mast)"
          d="M29 13h3v34h-3zM3 46h49v4h-5v5h-5v3H13v-3H8v-5H3Z"
        />
        <path
          fill="var(--sail)"
          d="M26 19v24H7v-5h4v-5h5v-5h5v-5h3v-4zm9 8h3v5h4v5h4v6H35z"
        />
        <path fill="var(--flag)" d="M29 9h14v5H29zM4 46h47v3H4Z" />
        <path
          fill="var(--foam)"
          d="M-18 57h34v3h-34zm57 0h48v3H39zm-31 6h41v2H8zm19 6h34v2H27Z"
        />
      </g>
      <path
        fill="var(--cape)"
        d="M922 19h6v3h4v-3h4v-2h6v3h-4v3h-5v3h-6v-3h-5Zm44 11h6v2h4v-3h6v3h-5v3h-6v-2h-5Z"
      />
    </svg>
  )
}
