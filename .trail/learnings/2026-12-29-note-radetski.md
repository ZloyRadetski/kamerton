---
title: "Страницы кэширует контроллер интерфейса, а очередь запросов живёт в сервисах"
author: Radetski
date: 2026-12-29
branch: main
id: l-9c4944c4
scope: repo
status: active
src: agent
touches:
  - Cargo.lock
  - Cargo.toml
  - ROADMAP.md
  - app/Cargo.toml
  - app/src/bind.rs
  - app/src/controller/build.rs
  - app/src/controller/login.rs
  - app/src/controller/mod.rs
  - app/src/controller/model.rs
  - app/src/controller/prefs.rs
---

## Decided
- Pages are cached in the UI controller, not in the services, because the controller is single-threaded and can show a remembered page in the same frame; a service answer is always async, otherwise the page flashes a loading state. Stale pages are shown at once and reread in the background.
- Identical simultaneous requests are merged, at most 4 run at once and 2 in the background, because opening one page used to send a burst that hit the rate limit. On "wait" the whole queue of that service stops.
- Resolving YouTube audio bypasses the queue, because music must not wait for pages.
- Searches are never written to disk, because they are private and stale in 30 minutes. Logout deletes the account's pages and all covers, because the covers folder does not know whose cover it holds.

## Tried and ruled out
- Caching inside the services: dropped because likes and playlist edits are hard to invalidate there and the loading flash stays.
- Collecting parallel requests until the first error: dropped because one failure silently discarded the other artists and tracks.

## Watch out
- Searches are now aborted midway, so code inside a request must survive cancellation at any await, otherwise renewed cookies are lost.
- Playlist downloads read the list past the cache on purpose, because they need the current list.
- Bump the format version when saved fields change meaning, otherwise old files are read wrongly.

In the code: app/src/controller/pages.rs, app/src/controller/pages/saved.rs (VERSION), app/src/disk.rs, crates/core/src/gate.rs, Service::late / late_shelves.
