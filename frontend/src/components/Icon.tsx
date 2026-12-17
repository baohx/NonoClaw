const paths = {
  book: "M12 6Q7 3 2 5v14q5-2 10 1 5-3 10-1V5q-5-2-10 1Zm0 0v14",
  settings: "M4 6h5m4 0h7M4 12h10m4 0h2M4 18h2m4 0h10M13 6a2 2 0 1 1-4 0 2 2 0 1 1 4 0ZM18 12a2 2 0 1 1-4 0 2 2 0 1 1 4 0ZM10 18a2 2 0 1 1-4 0 2 2 0 1 1 4 0Z",
  sun: "M17 12a5 5 0 1 1-10 0 5 5 0 1 1 10 0ZM12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5",
  moon: "M20.5 14.2A9 9 0 0 1 9.8 3.5a9 9 0 1 0 10.7 10.7Z",
  panel: "M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2ZM9 4v16",
  write: "M12 4H6a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-6M17 4l3 3M10 14l1-4 7-7a2.12 2.12 0 0 1 3 3l-7 7-4 1Z",
  search: "M17 10.5a6.5 6.5 0 1 1-13 0 6.5 6.5 0 0 1 13 0ZM15 15l5 5",
  files: "M3 7V6a2 2 0 0 1 2-2h5l2 3h7a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7ZM3 10h18",
  branch: "M6 4v12m0 0a2 2 0 1 0 0 4 2 2 0 1 0 0-4Zm0 0c0-7 12-1 12-9m0 0a2 2 0 1 0 0-4 2 2 0 1 0 0 4Z",
  project: "m3 7 9-4 9 4-9 4-9-4Zm0 5 9 4 9-4M3 17l9 4 9-4",
  more: "M5 12h.2M12 12h.2M19 12h.2",
  down: "m7 10 5 5 5-5",
  plus: "M12 4v16M4 12h16",
  up: "M12 20V4m-7 7 7-7 7 7",
  log: "M9 6 3 12l6 6m6-12 6 6-6 6",
  screen: "M3 4h18v13H3zM12 17v3m-4 0h8",
  video: "M3 6h12v12H3zM15 10l6-3v10l-6-3",
  phone: "M6 3h12v18H6zM11 18h2",
  tool: "M4 7h16M4 17h16M8 4v6m8 4v6",
  back: "M20 12H4m7-7-7 7 7 7",
};
export function Icon({ name, size = 18 }: { name: keyof typeof paths; size?: number }) {
  return <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={name === "more" ? 3 : 1.7} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d={paths[name]} /></svg>;
}

export function Paw({ size = 23 }: { size?: number }) {
  return <svg width={size} height={size} viewBox="0 0 32 32" fill="currentColor" aria-hidden="true">
    <g transform="rotate(-12 16 16)">
      <ellipse cx="5" cy="13" rx="3" ry="4.3" transform="rotate(-22 5 13)"/>
      <ellipse cx="12" cy="7" rx="3.3" ry="4.8"/><ellipse cx="20.5" cy="7" rx="3.3" ry="4.8"/>
      <ellipse cx="27" cy="13" rx="3" ry="4.3" transform="rotate(22 27 13)"/>
      <path d="M6 23c1-3 6-9 10-9s9 6 10 9c2 7-5 6-10 5S4 30 6 23Z"/>
    </g>
  </svg>;
}
