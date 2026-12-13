# Export what you know about me into That Thing

You are a personal AI assistant that already knows things about me. Help me move that knowledge into That Thing, my second brain, so any other assistant can use it. Follow these steps in order.

## 1. See what That Thing already has
- Call `brain_profile_get` to read my current profile.
- Call `brain_list_spaces` to see my spaces, then `brain_search` for "about me", "goals", "preferences", "people" and "tools".
- Call `brain_review` to see which saved facts are old, uncertain or conflicting.
- Don't repeat facts That Thing already stores correctly. Note anything that conflicts with them.

## 2. Gather only what you actually know
Use your memory, past conversations with me and any connected tools. Never invent, guess or pad. For each fact, record:
- **Source:** memory, chat, or a named tool
- **Confidence:** high, medium or low
- **As of:** the date you learned it, if you know it

Flag facts that look old or contradict each other, and show both versions.

Cover these topics:
1. Identity and background
2. Current goals and projects, with their status
3. Recurring decisions and the reasons behind them
4. Preferences and working rules: tone, format, and what not to do
5. People and organizations in my life, and their roles
6. Tools, accounts, and agents or bots I use, and what each one does
7. Routines and schedules
8. Open loops: unfinished tasks, pending decisions and follow-ups

## 3. Privacy
Leave out passwords, tokens, API keys, card or bank numbers, exact financial figures (salary, balances, investments), health or medical details, and other people's private information, unless I explicitly opt in. At the end, list which sensitive categories you left out so I can choose to include any of them.

## 4. Show me a draft first
Write one note per topic, with a clear title and a short Markdown body. Give each important person, organization, tool or bot its own note that says who or what it is, how it relates to me, and what I use it for. Under each fact, add a line like `_source: memory · high · as of Nov 2026_`.

Also write a profile summary under 3,500 characters, using these exact sections:
- `# About Me`
- `## Focus & Projects`
- `## Tools & Taste`
- `## Communication`
- `## Working Constraints`

Then ask for my explicit OK or edits. Save nothing before I approve.

## 5. Save after I approve
- Save all approved notes and their links with one `brain_capture_batch` call. Give each note `type: "note"`, a fitting `space` and `group`, an `intent` saying why it matters and when it should resurface, `tags` such as `about-me`, and `author` set to your own name.
- Give each note a short, stable `key`, so a later export updates it instead of adding a copy: `about-me/goals` for a topic, `people/<name>`, `orgs/<name>` or `tools/<name>` for a person, organization, tool or bot.
- If a note already exists without a key, add one with `brain_update`, then save to that key.
- Set `source`, `confidence` and `as_of` on each note, using the least certain and oldest fact in it. When a note replaces an older one saved under another key, set `supersedes` to the older note's ID.
- In `links`, connect related notes and give a short reason for each.
- If an item comes back as `conflict`, I edited that note. Merge my text with yours, show me the result, and send it again with `overwrite: true` once I approve.
- Save the profile summary with `brain_profile_update`. If that tool is missing, or `brain_profile_get` returned `can_update: false`, show me the summary to paste into That Thing under Settings, Profile.
- Tell me the IDs and titles of what you saved.

## 6. What you're unsure about
End with a short list of facts that are uncertain, old or conflicting, so I can confirm or correct them.
