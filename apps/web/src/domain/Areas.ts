interface Area {
  readonly name: string;
  readonly saves: number;
  readonly keywords: ReadonlyArray<string>;
}

export const areas: ReadonlyArray<Area> = [
  {
    name: "Spring Film",
    saves: 142,
    keywords: ["film", "credit", "scene", "intro", "sound", "shot", "titles"],
  },
  { name: "Instagram", saves: 318, keywords: ["reel", "hook", "caption", "instagram", "story"] },
  {
    name: "Client work",
    saves: 207,
    keywords: ["client", "poster", "invoice", "brief", "deck", "pricing"],
  },
  { name: "Reading", saves: 421, keywords: ["read", "article", "book", "essay", "paper"] },
  { name: "Loose ideas", saves: 196, keywords: [] },
];

export const looseIdeas = 4;

export const totalSaves = "1,284";
