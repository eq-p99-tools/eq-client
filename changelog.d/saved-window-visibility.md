- Keep which windows are showing per character between runs, as the
  official client keeps each window's `Show` (Titanium eqgame.exe 0x5a2660,
  0x5a1cd0): the player, target, group, pet, effects and short effects
  windows, the spell gems and the hotbar. A character new to this client
  starts as the installed client's `UI_<character>_<world>.ini` last left
  them. Before, a hidden window came back on the next run and one
  character's choices carried over to the next in the same run.
- Pet Info is the player's to show and close with or without a pet, as its
  key does in the official client (0x4619cd, command 0xa8). With Pet Window
  Popup on, a new pet shows it and the pet's loss closes it (0x5422b5); with
  it off neither does anything. Before, it could not be shown without a pet,
  and hiding it lasted through the next pet.
