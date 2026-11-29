# Titanium Options audit

Remaining differences from the installed Titanium Options window. Titanium default and Velious have the same seven stock tabs. Update these tables in the PR that implements each option. Remove completed rows and narrow partial rows to the behavior still missing.

**Pending in-game checks.** On Titanium default and Velious, check picker dismissal, Colors row alignment, QoL spacing and skin switching. Verify the page scrollbar appears on overflow and can reach the marked additions. Compare Spell and Env density, opacity and near clipping with both families visible, and check the spell caster filter. On TAKP, check the numbered Colors controls with an installed skin.

**Trivial** means a local UI or binding change. **New feature** means the underlying behavior or service still needs work. **Skip** records a deliberate difference. For controls already supported and their placement, see [Settings](settings.md) and [Skin extensions](skin-extensions.md).

**Pending display checks.** In default and Velious, exercise the live font selector, gamma, sky, LOD and clipping, and verify saved values after restarting. Compare shadows and Advanced Lighting in equivalent outdoor and interior views. Compare Better Water reflections across sizes and intervals, and check Loading Screen on admission and zoning. Verify measured pacing with the existing Max FPS cap in a window and in borderless fullscreen.

**Remaining native detail.** The renderer uses its own directional sky gradient and cloud layers. Correspondence to the original client's zone-authored sky recipes, Advanced Lighting path and native LOD thresholds remains unverified.

## General

| Option | Remaining difference | Rating | Work or reason |
| --- | --- | --- | --- |
| Allow SysInfo Send | Missing | Skip | The historical vendor reporting service has no destination in this client. |
| Fast AA Purchase | No interactive AA purchase confirmation | New feature | The local Titanium session can submit an explicit rank-training request from a script. Native Fast AA controls the AA window's purchase confirmation. The window and its confirmation flow still need implementation. |
| Auto Consent Group | Available on Titanium with EQEmu | New feature | Verify a server-side update and authoritative profile readback on each other backend before enabling it there. |
| Auto Consent Raid | Available on Titanium with EQEmu | New feature | Verify a server-side update and authoritative profile readback on each other backend before enabling it there. |
| Auto Consent Guild | Available on Titanium with EQEmu | New feature | Verify a server-side update and authoritative profile readback on each other backend before enabling it there. |
| Fast Advanced Merchant Purchase | No adventure merchant purchase flow | New feature | The stock row covers adventure merchant purchases. The client currently exposes ordinary coin merchants. Implement adventure offers, price and point custody, purchase results and confirmation before adding this row. |
| Fast Leadership Purchase | No leadership purchase flow | New feature | Decode leadership points, ranks and purchase results and add the purchase and confirmation flow. |
| Sound Realism | Software reverb | Partial | Titanium's 0-100% control scales spatial reverb separately from volume. The modern audio backend uses its own short room reflections. Miles room response remains unverified. |

## Display

| Option | Remaining difference | Rating | Work or reason |
| --- | --- | --- | --- |
| Video Modes | No exclusive display-mode dialog | Skip | Resizing the window sets its size. Borderless fullscreen follows the desktop mode. The in-game Max FPS control sets the frame cap independently. |

### Display → Player

| Option | Remaining difference | Rating | Work or reason |
| --- | --- | --- | --- |
| Opacity | Rigid equipped effects | Partial | Controls continuous EQG effects attached to equipped items with installed model points. |
| Filter | Equipped effects use owner filter | Partial | The held effect follows the player or spawn that owns the item. Effects on skeletal EQG models and animation triggers remain pending. |
| Density | Independent equipped-effect births | Partial | Changes continuous actor effect rates, including off. |
| Near Clip | Independent equipped-effect clip | Partial | Clips actor sprites by the camera distance setting. |

### Display → Video Modes dialog

| Option | Remaining difference | Rating | Work or reason |
| --- | --- | --- | --- |
| Video resolution | Uses the window or desktop size | Skip | The player resizes the window or uses borderless fullscreen. |
| Refresh rate | Set by Windows | Skip | Borderless fullscreen uses the monitor’s current desktop refresh rate. |
| Bit depth | Missing | Skip | No user-selectable legacy display-depth path is exposed by the renderer. |
| Accept | No exclusive mode to apply | Skip | Window resizing and the existing fullscreen switch take effect directly. |

### Display → Advanced dialog

| Option | Remaining difference | Rating | Work or reason |
| --- | --- | --- | --- |
| Water swap | Missing stock control | Skip | No equivalent legacy rendering path has been identified. Keep Better Water as its own option. |
| Vertex shaders | Missing | Skip | The modern renderer requires shaders. |
| Pixel shaders 1.1 | Missing | Skip | No selectable DirectX 8 shader-model path. |
| Pixel shaders 1.4 | Missing | Skip | Same obsolete hardware path. |
| Pixel shaders 2.0 | Missing | Skip | Same obsolete hardware path. |
| Card features list | Missing | Skip | A historical GPU capability checklist would describe the wrong graphics API. |

## Mouse

| Option | Remaining difference | Rating | Work or reason |
| --- | --- | --- | --- |
| Mouse Look | One held-button mode | Skip | Keep the existing held look. The native saved enable control and separate engage command are outside the chosen input model. |

## Keys

| Option | Remaining difference | Rating | Work or reason |
| --- | --- | --- | --- |
| Assignment list | Additional native commands | Partial | Fullscreen and supported Titanium window commands have editable assignments. The selector shortcut opens the corner menu. The implemented actions include held zoom, cycling the two attached camera views, separate first-person and chase assignments, and separate Clear Target and Close Top Window assignments. Group member slots, nearest PC/NPC, separate category cycles and last-two target recall now use received actor and roster state. Group-member target-of-target on a repeated slot press still lacks a received field. Native category line-of-sight and mount substitution edge cases, additional native camera modes and service windows without a client equivalent remain open. |

## Filters

| Option | Remaining difference | Rating | Work or reason |
| --- | --- | --- | --- |
| Applying filter changes | Different timing and storage | Skip | Keep per-character profiles and the supported server update rules. A second toggle would not improve this. |

## Colors

| Option | Remaining difference | Rating | Work or reason |
| --- | --- | --- | --- |
| Chat color 86 | The row still has a numeric label | Trivial | Identify its message category before assigning a name. |

## Mail

| Option | Remaining difference | Rating | Work or reason |
| --- | --- | --- | --- |
| Address-book path and Browse | Missing | Skip | A legacy local path chooser adds little on its own. Revisit storage if an address book is implemented. |
| Mail forwarding, notifications and address-book deletion confirmation | No supported account mail service is identified | Skip | Keep these controls inactive. Revisit if a supported server offers mail. |

## QoL (client-added tab)

| Option | Remaining difference | Rating | Work or reason |
| --- | --- | --- | --- |
| Dedicated QoL tab | Titanium has no equivalent tab | Skip | Keep client-only settings here when they have no native destination. The Ordinary and Dangerous headings distinguish these settings. Individual risk markers are intended for additions placed on stock tabs. |
