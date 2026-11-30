- Send guild, group, corpse, spellbook, alternate advancement, listing, loot,
  social and report commands through eq-network's stamped command groups
  (`ClientCommand::Guild(stamp.on(GuildCommand::..))` and so on), following
  the raid commands. `eq_client_core` re-exports `SpellbookCommand` and
  `alternate_advancement::AdvancementCommand`. No behavior change.
