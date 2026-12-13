export const kinds = ["All Items", "Notes", "Links", "Screenshots"] as const;
export type Category = (typeof kinds)[number];
export interface Save {
  title: string;
  kind: Exclude<Category, "All Items">;
  text: string;
  date: string;
  why?: string;
  photo?: boolean;
  points?: string[];
}

export const examples: Save[] = [
  {
    title: "Hike in the North Cascades",
    kind: "Notes",
    date: "Today, 10:24 AM",
    text: "Trail ideas for a summer trip:",
    points: ["Maple Pass Loop", "Sahale Arm", "Camp overnight if the weather’s good"],
    photo: true,
    why: "Pick a route for our summer trip.",
  },
  {
    title: "A field guide to alpine meadows",
    kind: "Links",
    date: "Yesterday",
    text: "A guide to the wildflowers along the trail at Maple Pass. Look for glacier lilies in early summer.",
    why: "Bring this along on the hike.",
  },
  {
    title: "View from the ridge",
    kind: "Screenshots",
    date: "Monday",
    text: "North Cascades, Washington",
    photo: true,
    why: "A reference for the opening shot of the film.",
  },
  {
    title: "Opening credits",
    kind: "Notes",
    date: "Sunday",
    text: "Use the sound of footsteps over the first few titles. Cut to the wide mountain shot when they stop.",
    why: "Try this in the next film edit.",
  },
];

export const searchable = (note: Save) =>
  [note.title, note.text, note.why, ...(note.points ?? [])].join(" ").toLowerCase();
