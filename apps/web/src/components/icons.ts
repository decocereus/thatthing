// 16px line icons, the Mac app's set. Each is one path.
export const paths = {
  note: "M3.5 2.5h9v11h-9z M6 6h4 M6 8.5h4 M6 11h2",
  voice: "M4 6.5v3 M6.5 4v8 M9 5.5v5 M11.5 3.5v9",
  article:
    "M8 2a6 6 0 1 0 0 12a6 6 0 0 0 0-12 M2 8h12 M8 2c2.2 2 2.2 10 0 12 M8 2c-2.2 2-2.2 10 0 12",
  image: "M2.5 3.5h11v9h-11z M2.5 10.5l3-3 3 3 2-2 3 3",
  link: "M6.5 9.5l3-3 M7 4.5l1-1a2.5 2.5 0 0 1 3.5 3.5l-1 1 M9 11.5l-1 1a2.5 2.5 0 0 1-3.5-3.5l1-1",
  plus: "M8 3.5v9 M3.5 8h9",
  chevron: "M4.5 6.5l3.5 3.5 3.5-3.5",
  up: "M8 12.5v-9 M4.5 7l3.5-3.5 3.5 3.5",
  settings: "M3 5h6 M12 5h1 M3 11h1 M7 11h6 M10.5 3.5v3 M5.5 9.5v3",
  right: "M6.5 4.5l3.5 3.5-3.5 3.5",
  edit: "M3 13l.5-2.5 7-7 2 2-7 7z",
} as const;

export type IconName = keyof typeof paths;
