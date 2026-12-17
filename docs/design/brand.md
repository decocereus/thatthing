# That Thing

The product is **That Thing**. Use **thatthing.app** on the web, **thing** in terminal examples, and **thatthing** as the MCP server name.

That thing you saved? Found it.

That Thing saves a note, link, or screenshot on a Mac. The design should help people recognize their own material when they return. Give the title and the reason for saving it more space than the file type, date, or agent activity.

## Sun and waves

The red sun over three ink strokes follows the reflection in the lake illustration. On a dark background the strokes turn warm white. The menu bar uses a single color so macOS can adapt it to the desktop. In Quick Capture each keystroke moves one wave. When a note is saved, the sun briefly takes the color of its destination.

The web mark lives in [Mark.astro](../../apps/web/src/components/Mark.astro). [ThatThingMark.swift](../../apps/macos/Sources/ThatThingMac/UI/Design/ThatThingMark.swift) draws the native mark and Dock icon. Update the [Finder icon](../../apps/macos/ThatThing.icns) and [favicon](../../apps/web/public/favicon.svg) with any changes to the silhouette.

## Mac workspace

| Use | Light | Dark |
| --- | --- | --- |
| Reading background | `#FFFFFF` | `#1C1D20` |
| Input and raised panel | `#FFFFFF` | `#252629` |
| Primary text | `#202125` | `#F4F4F5` |
| Secondary text | `#51535A` | `#BFC1C7` |
| Interactive accent | `#235C97` | `#93BFFA` |
| Sun | `#EB5127` | `#FF8055` |

Use Geist throughout the workspace. Keep navigation in the collapsible sidebar. Show recent saves on Ask and Brain, and type filters in Library. Give the composer one outline, and keep its actions on a single line.

## Website and welcome screen

Use Newsreader for the Mac welcome wordmark. On the website, set the headline in bold Geist with “Found it.” in italic Newsreader. Use near-black ink on warm ivory, with the orange of the folder for accents.

Keep the lake illustration on the Mac welcome screen. The website pairs the headline with a separate still life of an orange folder. Keep the folder beside the copy on desktop and below the actions on phones. Never place text over the artwork.

## Product language

Name the action and its destination. “Save to Reading” tells the user where to look later. “Search your saves” describes a local operation. When a question goes to an agent, keep the chosen agent visible beside the input.
