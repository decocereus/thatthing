// The sample saves in the app window. The same few thoughts turn up across
// the page, so it reads as one person's brain.

/** What a save is. Each kind has an icon of the same name. */
type SaveKind = "note" | "voice" | "article";

interface RecentSave {
  readonly kind: SaveKind;
  readonly title: string;
  readonly area: string;
  // What happened to it since, and whether an agent did it.
  readonly status: string;
  readonly byAgent: boolean;
  readonly time: string;
}

export const recentSaves: ReadonlyArray<RecentSave> = [
  {
    kind: "note",
    title: "what if the credits run backwards",
    area: "Spring Film",
    status: "Codex picked this up",
    byAgent: true,
    time: "1:04 am",
  },
  {
    kind: "voice",
    title: "the intro could just be the sound of the room",
    area: "Spring Film",
    status: "2 connections",
    byAgent: false,
    time: "12:51 am",
  },
  {
    kind: "article",
    title: "Storytelling in thirty seconds",
    area: "Instagram",
    status: "3 connections",
    byAgent: false,
    time: "Yesterday",
  },
];

export const suggestions: ReadonlyArray<string> = [
  "Pick up last night’s saves",
  "What did I save about storytelling?",
  "Open Spring Film",
];

interface LibraryKind {
  readonly name: string;
  readonly count: string;
}

export const libraryKinds: ReadonlyArray<LibraryKind> = [
  { name: "All", count: "1,284" },
  { name: "Articles", count: "312" },
  { name: "Videos", count: "96" },
  { name: "Images", count: "540" },
  { name: "Notes", count: "301" },
  { name: "Voice", count: "35" },
];

export const selectedKind = "Articles";

interface Article {
  readonly title: string;
  readonly detail: string;
  readonly area: string;
}

/** The first one is open in the detail pane. */
export const articles: ReadonlyArray<Article> = [
  {
    title: "Storytelling in thirty seconds",
    detail: "Essay · 8 min read · Yesterday",
    area: "Instagram",
  },
  {
    title: "Writing captions people finish",
    detail: "Guide · 5 min read · Sunday",
    area: "Instagram",
  },
  {
    title: "Notes on natural light interviews",
    detail: "Blog post · 11 min read · 2 Dec",
    area: "Spring Film",
  },
  {
    title: "A short history of title sequences",
    detail: "Essay · 14 min read · 29 Nov",
    area: "Spring Film",
  },
  {
    title: "Pricing a small studio",
    detail: "Blog post · 6 min read · 27 Nov",
    area: "Client work",
  },
  { title: "Why first lines matter", detail: "Essay · 4 min read · 21 Nov", area: "Reading" },
  {
    title: "The case for shorter edits",
    detail: "Newsletter · 7 min read · 18 Nov",
    area: "Reading",
  },
];

export const openSave = {
  kind: "Article · 8 min read",
  title: "Storytelling in thirty seconds",
  area: "Instagram",
  savedAt: "Yesterday, 6:40 pm",
  why: "For the Instagram series. You wanted a tighter way to open each reel.",
  connections: [
    "Reel 04 script draft",
    "Hooks that worked in March",
    "what if the credits run backwards",
  ],
  activity: [
    { text: "Claude Code read this, today 9:14", byAgent: true },
    { text: "Used in three draft hooks, 9:20", byAgent: false },
  ],
} as const;
