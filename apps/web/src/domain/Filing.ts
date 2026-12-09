import { areas } from "./Areas.ts";

/**
 * The area a thought would be filed under: the one with the most of its
 * keywords in the text, the earlier area on a tie, or `undefined` when no
 * keyword is there. A stand-in for the app's classifier, for the demo.
 */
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
