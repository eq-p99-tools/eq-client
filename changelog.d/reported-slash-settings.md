### Added

- `/showgrass`, `/reversesound`, `/invwinlabels`, `/mixahead` and `/dopropertinting` answer with the Titanium client's lines (colour 0x111) and remember the value for the run, starting from `eqclient.ini`. The Titanium client only saves and reports `/reversesound` and `/invwinlabels`; this client has nothing to apply the other three to either (no grass in Project 1999 zones, no sound mix-ahead, armor tinting drawn one way). This client never writes `eqclient.ini`.

### Changed

- The screenshot key's notes say it never writes `eqclient.ini` (it does write into the game's Screenshots folder).

### Fixed

- `/invwinlabels`'s "Inventory Window Labels" line now reaches the log file too, as the program's own English words.
