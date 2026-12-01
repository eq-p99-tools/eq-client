- Scripts can name inventory places from 1: `click("pack", 1)` to `click("pack", 8)` for the
  carried pack slots, and `click("bag", pack, cell)` for cell 1 to 10 of the bag in a pack slot.
- Action arguments can be int expressions, such as `click("bag", 2, i + 1)` in a loop; they are
  put together and checked when the action runs.
- New script readings: `item_name(pack[, cell])`, `item_count(pack[, cell])`, `is_bag(pack)`,
  `bag_size(pack)`, `bag_open(pack)`, `cursor.name`, `cursor.count` and `inventory.open`.
