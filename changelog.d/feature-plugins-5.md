- Let eight more features register themselves as plugins: the server's
  dialogs, the animated textures, the daylight, Rich Lighting, the spell
  effects, the sounds, the zone's audio and the name tags. Each keeps its
  systems in their order and names the systems it sits between, so the
  order of the frame is the same. The scene's and the sound's plugins are
  registered together in `systems::scene`. No behavior change is intended.
  One order from the batch before is new and stays: typed casts and corpse
  openings (`cast_loot::run`) now always run before the melody
  (`hud::melody::melody`) in a frame, where the two had no order between
  them and only both followed `hud::actions`.
