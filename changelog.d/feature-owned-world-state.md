- Let three features own their part of the client's world (architecture
  review 2026-11-29, D2): the guild's names, members, refusal and
  invitations are `world::guild::Guild`, the raid with its invitation and
  news on the way is `world::raid::Raids`, and the group with its invitation
  and join on the way is `world::group::Groups`. Each applies its own news
  (`self.guild.apply(update, player)`), and the world's fields for them are
  one each. The world's readers are unchanged. No behavior change.
