- Let the mouse wheel zoom the character-select preview and take over its
  automatic orbit, an approved departure from Titanium. Reuse the in-game
  wheel scale and zoom option; UI-owned scrolls keep their own wheel input.
  Bound zoom-out to twice each highlight's initial frame and restore framing
  and automatic orbit when another character is highlighted.
  Scripts can use `wheel("preview", lines)` through the same preview input
  path, scoped to the loaded highlighted character and uncovered UI space.
  Existing `wheel("world", lines)` remains world-only.
