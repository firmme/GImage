Winit 0.30.13, exact crates.io package, Apache-2.0.
Local Windows-only fix: keep fullscreen client bounds separate from maximized work area, save original WINDOWPLACEMENT before the transition, preserve maximized state and avoid intermediate ShowWindow restore/maximize. Other platform implementations are unchanged.

GImage Windows-only touchpad support: dynamically opt into system precision touchpad gesture delivery when available, forward touchpad pointers to the OS gesture recognizer, and classify native touchpad wheel messages as pixel scroll without altering ordinary mouse ticks or Ctrl+wheel. Older Windows versions retain the standard wheel API.
