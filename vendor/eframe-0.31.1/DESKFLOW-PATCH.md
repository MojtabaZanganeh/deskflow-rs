This directory contains the crates.io eframe 0.31.1 package with one change in
src/native/run.rs.

On Windows, hidden windows do not receive RedrawRequested. The original
scheduler could leave ControlFlow::Poll active after a discarded redraw.
That consumes an entire CPU core while the app is hidden in the system tray.

The patch always selects a sleeping control flow and processes hidden-window
updates directly at a maximum of five per second. Visible-window redraws stay
event driven. A recursion guard protects updates that schedule another repaint.

Upstream source is https://github.com/emilk/egui/tree/0.31.1/crates/eframe.
The package is licensed under MIT or Apache-2.0.
