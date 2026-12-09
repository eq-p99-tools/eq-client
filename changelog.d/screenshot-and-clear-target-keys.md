### Added

- The keypad's minus key takes a screenshot, as the Titanium client's key 143 does: it says its line at once and, on the next frame, writes the picture to `Screenshots\EQnnnnnn.bmp` in the game's folder. The type and the first number come from `ScreenshotType` and `ScreenshotNumber` in `eqclient.ini`; numbers already taken are skipped, and this client never writes the ini.
- Dropping the target with Escape or the Clear Target key now says the Titanium client's line 12375, only when there was a target to drop.
