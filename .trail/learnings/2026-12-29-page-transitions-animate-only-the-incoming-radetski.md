---
title: Page transitions animate only the incoming page and start their clock on the second frame
author: Radetski
date: 2026-12-29
branch: main
cost: { minutes: 69, tokens: 821678 }
id: l-0aa6179f
scope: repo
status: active
src: agent
touches:
  - app/ui/state.slint
  - app/src/bind.rs
  - crates/ytmusic/src/parse/pages.rs
---

## Decided
- Only the new page animates in; the old one is gone at once, because pages are one shared list and keeping two alive would double the work.
- The controller says where a page comes from (tab left/right, forward, back, inner list), the UI only plays it. Typing and refreshing never animate.
- Popups stay mounted while closing, and the binding layer keeps their last text so they do not go empty on the way out.
- Клипы и анимированные обложки есть только у YouTube Music, because для Spotify пользователь выбрал «ничего».
- Клип включается сам, как только трек играет и большую обложку видно: так выбрал пользователь, приняв лишний трафик и расход заряда. Есть два переключателя в настройках.
- Ведущий — звук. Картинка идёт без звука и подстраивается под место в треке, because сбой видео не должен мешать музыке.
- Клип из поиска берём, только если исполнитель и название те же, а длина отличается не больше чем на секунду, otherwise это другая запись и картинка разъедется со звуком. Если YouTube сам прислал пару с картой отрезков, длина может отличаться.
- Клипа нет — берём анимированную обложку альбома из каталога Apple Music, because у YouTube Music своих нет. Туда уходят название, исполнитель и альбом.

## Tried and ruled out
- Fading from exactly zero: fully transparent items are not drawn, so the heavy first frame landed inside the animation and the page looked blank for about 130 ms. It starts at 1% now.
- Starting the clock on the click: the first frame builds the page and ate the beginning.
- Сбрасывать показ, когда нужна картинка крупнее: старый ролик начинался заново. Теперь он идёт, пока новый не найден.

## Watch out
- The software renderer does not scale items, so scaling (current lyrics line) must stay a bonus.
- Opening a collection makes the section "Collection", so no navigation tab is active then; do not fall back to Settings.
In the code: Nav.begin-turn/tick-turn and Flight in app/ui/state.slint, Turn in types.slint, keep_closing/sync_items in app/src/bind.rs.
- На ПК кадры даёт внешний ffmpeg, и список разрешённых протоколов обязан включать прокси, otherwise при системном прокси клип молча не показывается. Обычные тесты этого не видят, ловит только живой.
- YouTube временами отвечает анонимным запросам «слишком много запросов»: упавший живой тест стоит повторить через минуту, прежде чем искать ошибку.

In the code: `httpproxy` в `-protocol_whitelist`; живые тесты `cargo test -p kamerton real_clip -- --ignored` и `downloads_a_real_cover`.
