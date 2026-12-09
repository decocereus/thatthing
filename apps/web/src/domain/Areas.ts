// The areas of the sample brain every picture on the page is drawn from.
// An area's index picks its colour: --a0 to --a4.
interface Area {
  readonly name: string;
  readonly saves: number;
  // Words that file a new thought under this area.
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

// Where a thought goes when no area's words are in it.
export const looseIdeas = 4;

export const totalSaves = "1,284";
