- Move every inline test module of 300 lines or more to a file of its own
  beside its parent, as `<parent>/<name>.rs` (architecture review 2026-11-29,
  R3): 94 modules, about 78,900 lines. The tests themselves are unchanged.
