This directory contains the crates.io eframe 0.31.1 package with changes in
src/native/run.rs and src/native/epi_integration.rs.

On Windows, hidden windows do not receive RedrawRequested. The original
scheduler could leave ControlFlow::Poll active after a discarded redraw.
That consumes an entire CPU core while the app is hidden in the system tray.

The patch always selects a sleeping control flow and processes hidden-window
updates directly at a maximum of five per second. Visible-window redraws stay
event driven. A recursion guard protects updates that schedule another repaint.
Timer-driven hidden updates run inside the event loop context.

The first rendered frame also honors an explicitly hidden root viewport. The
original unconditional set_visible(true) made the startup tray option ineffective.
The app can still show its window through normal viewport commands.

Upstream source is https://github.com/emilk/egui/tree/0.31.1/crates/eframe.
The package is licensed under MIT or Apache-2.0.
