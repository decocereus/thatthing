import { areas } from "./Areas.ts";

export const guessArea = (text: string): number | undefined => {
  const lower = text.toLowerCase();
  let best: number | undefined;
  let bestScore = 0;
  areas.forEach((area, index) => {
    const score = area.keywords.filter((word) => lower.includes(word)).length;
    if (score > bestScore) {
      bestScore = score;
      best = index;
    }
  });
  return best;
};
