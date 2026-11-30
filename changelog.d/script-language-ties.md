The script language no longer reaches into the renderer for its click names,
window names, text limits or queued steps, and it reads client fields through
one `Observe` trait that the renderer's reader implements. This prepares
moving the language to its own crate. No behavior change is intended.
