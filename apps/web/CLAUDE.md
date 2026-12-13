# That Thing website

The marketing page, built as a static Astro site with TypeScript for the interactive previews.

## Commands

- `pnpm dev` starts the dev server.
- `pnpm build` type-checks with `astro check`, then writes static HTML to `dist/`.
- `pnpm preview` serves the build in the background. `pnpm exec astro preview stop` stops it.

TypeScript is pinned to 6 because `astro check` does not support TypeScript 7 yet.

## Layout

- `src/pages/index.astro` is the page, in page order.
- `src/components/` holds the Astro components. `HeroShot`, `Install` and `BrainGrowth` each end with a `<script>` that starts their behaviour.
- `src/scripts/` holds that behaviour as plain TypeScript working on the DOM.
- `src/domain/` holds sample data and the logic for local search, filing, and the library graph.
- `src/styles/` is plain CSS. `tokens.css` holds the shared palette and type choices, `app-window.css` draws the app window, `site.css` is the page, `capture.css` is the capture demo.

## Design

- Follow [That Thing’s brand guide](../../docs/design/brand.md) for type, color, and artwork.
- Keep sections open. Use hairlines between them and reserve window chrome for product previews.
- Keep the headline and folder in separate grid columns. Stack them on phones. The tour works entirely in memory and must never send visitor notes to an agent or server.
- Integration logos in `public/integrations/` come from `@lobehub/icons-static-svg` 1.107.0 with the MIT license in that directory.
