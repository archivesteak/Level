# Level

A map engine for apps, written in Rust. It draws vector-tile maps with a GPU renderer (wgpu) on Android, iOS and
desktop. It has native SDKs for Kotlin (Compose) and Swift (SwiftUI) and its own readable style format.

It does the job MapLibre Native does, without being a drop-in replacement: the API, the style format and the internals
are all new.

Status: **in development.** Milestones L0–L3 are done and L4 (interaction and data) is under way. Read
[`docs/PLAN.md`](docs/PLAN.md) for the design, the library choices and the milestones.

The first app built on Level is HazardGrid (`../HazardGrid`).
