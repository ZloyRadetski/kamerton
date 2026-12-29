---
title: "Плавная пауза и наложение треков есть только там, где звук играем мы сами"
author: Radetski
date: 2026-12-29
branch: playback-controls
id: l-170b6c4d
scope: repo
status: active
src: agent
touches:
  - app/src/bind.rs
  - app/src/controller/build.rs
  - app/src/controller/downloads.rs
  - app/src/controller/film.rs
  - app/src/controller/mod.rs
  - app/src/controller/model.rs
  - app/src/controller/pages.rs
  - app/src/controller/pages/saved.rs
  - app/src/controller/prefs.rs
  - app/src/controller/tests.rs
---

## Decided
- Плавность и наложение работают только для YouTube Music. В Spotify вместо настроек показано объяснение: правила Spotify запрещают накладывать треки, а звуком там управляет отдельный плеер.
- Наложения нет между треками одного альбома, при повторе того же трека и если любой из двух короче 30 секунд: живые записи и альбомы без пауз иначе портятся.
- Если следующий трек не успел загрузиться, наложение становится короче. Тишину ради полной длины не вставляем.
- Перемотка и нехватка сети оставляют прежнее короткое затухание: длинное ощущалось бы как задержка.
- Плавная пауза включена сразу, наложение по умолчанию выключено.

## Tried and ruled out
- Настройки в сохранённом состоянии сессии: они принадлежат приложению, поэтому сессия получает их при запуске и повторяет каждому включённому движку.

## Watch out
- Обрыв трека из-за ошибки нельзя принимать за его конец, иначе наложение спрячет ошибку сети.
- В звуковом потоке нельзя блокировать и выделять память; отыгравший трек отдаётся на удаление другому потоку.

In the code: crates/player/src/render.rs (overlap, mix), crates/player/src/engine.rs (plan_overlap), Capabilities.transitions, Command::SetTransitions.
