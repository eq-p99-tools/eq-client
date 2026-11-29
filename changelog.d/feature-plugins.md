- Let a window register itself: the raid, reading, tracking, tradeskill and
  training windows are plugins that add their own state and systems to named
  slots of the frame (`systems::Slot`) instead of lines in the central
  listing. A test builds the frame's schedule with every plugin. No behavior
  change is intended; systems in one slot were already unordered among
  themselves.
