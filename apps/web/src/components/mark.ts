export const markDots = Array.from({ length: 6 }, (_, index) => {
  const angle = (index / 6) * 2 * Math.PI - Math.PI / 2;
  return {
    cx: (50 + Math.cos(angle) * 24).toFixed(1),
    cy: (50 + Math.sin(angle) * 24).toFixed(1),
    r: (3.4 + index * 0.95).toFixed(1),
  };
});
