//! Касания в правленом ядре Slint: карусель внутри вертикального списка.

use std::time::Duration;

use i_slint_core::input::TouchPhase;
use i_slint_core::platform::InternalEvent;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition};

slint::slint! {
    #[edition = "1.19"]
    export component Lists inherits Window {
        width: 300px;
        height: 400px;
        out property <length> page-y: page.content-y;
        out property <length> row-x: row.content-x;
        out property <bool> hovered: card.has-hover || below.has-hover;
        out property <bool> pressed: card.pressed;
        out property <int> clicks;
        out property <int> swipes;
        in-out property <bool> swipe-on: false;
        gesture := SwipeGestureHandler {
            enabled: root.swipe-on;
            handle-swipe-down: true;
            swiped => { root.swipes += 1; }
            page := Flickable {
                interactive: !root.swipe-on;
                content-height: 2000px;
                // Как в тексте песни: плавность не должна тормозить палец.
                animate content-y { duration: 260ms; }
                row := Flickable {
                    y: 0;
                    height: 200px;
                    content-width: 1500px;
                    card := TouchArea { clicked => { root.clicks += 1; } }
                }
                below := TouchArea {
                    y: 200px;
                    height: 1800px;
                    clicked => { root.clicks += 1; }
                }
            }
        }
    }
}

struct Finger<'a>(&'a Lists);

impl Finger<'_> {
    fn send(&self, phase: TouchPhase, x: f32, y: f32) {
        self.0.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch {
            id: 0,
            position: i_slint_core::lengths::LogicalPoint::new(x, y),
            phase,
            event_time: None,
            history: Default::default(),
        }));
    }

    /// Провести по точкам; между точками проходит `step` миллисекунд.
    fn drag(&self, step: u64, points: &[(f32, f32)]) {
        self.send(TouchPhase::Started, points[0].0, points[0].1);
        for (x, y) in &points[1..] {
            wait(step);
            self.send(TouchPhase::Moved, *x, *y);
        }
    }

    fn lift(&self, x: f32, y: f32) {
        self.send(TouchPhase::Ended, x, y);
    }
}

fn wait(ms: u64) {
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
}

fn lists() -> Lists {
    i_slint_backend_testing::init_no_event_loop();
    let ui = Lists::new().unwrap();
    ui.show().unwrap();
    ui
}

/// Палец идёт вбок с заметным уклоном: едет карусель, страница стоит.
#[test]
fn slanted_swipe_belongs_to_carousel() {
    let ui = lists();
    let finger = Finger(&ui);
    finger.drag(16, &[(250.0, 100.0), (244.0, 103.0), (232.0, 110.0), (200.0, 125.0), (150.0, 140.0)]);
    assert!(ui.get_row_x() < -60.0, "карусель: {}", ui.get_row_x());
    assert_eq!(ui.get_page_y(), 0.0);
    // Дальше палец уходит вниз: жест остаётся у карусели.
    wait(16);
    finger.send(TouchPhase::Moved, 150.0, 320.0);
    assert_eq!(ui.get_page_y(), 0.0);
    finger.lift(150.0, 320.0);
    assert_eq!(ui.get_clicks(), 0);
}

/// Взмах короче 100 мс прокручивает и ничего не открывает.
#[test]
fn quick_flick_scrolls_without_click() {
    let ui = lists();
    let finger = Finger(&ui);
    finger.drag(10, &[(250.0, 100.0), (225.0, 101.0), (190.0, 102.0), (150.0, 103.0)]);
    finger.lift(150.0, 103.0);
    assert!(ui.get_row_x() < -50.0, "карусель: {}", ui.get_row_x());
    let at_release = ui.get_row_x();
    wait(100);
    assert!(ui.get_row_x() < at_release, "нет разгона после взмаха");
    assert_eq!(ui.get_clicks(), 0);
    assert!(!ui.get_pressed());
}

/// Вертикальный жест над каруселью прокручивает страницу.
#[test]
fn vertical_swipe_belongs_to_page() {
    let ui = lists();
    let finger = Finger(&ui);
    finger.drag(16, &[(150.0, 180.0), (153.0, 172.0), (158.0, 150.0), (165.0, 100.0)]);
    finger.lift(165.0, 100.0);
    assert!(ui.get_page_y() < -40.0, "страница: {}", ui.get_page_y());
    assert_eq!(ui.get_row_x(), 0.0);
    assert_eq!(ui.get_clicks(), 0);
}

/// Касание нажимает, но наведения не оставляет.
#[test]
fn tap_clicks_and_leaves_no_hover() {
    let ui = lists();
    let finger = Finger(&ui);
    finger.drag(16, &[(150.0, 100.0), (152.0, 101.0)]);
    assert!(!ui.get_hovered());
    finger.lift(152.0, 101.0);
    assert_eq!(ui.get_clicks(), 1);
    assert!(!ui.get_hovered());
    // Долгое касание тоже.
    finger.drag(150, &[(150.0, 300.0), (150.0, 300.0)]);
    assert!(!ui.get_hovered());
    finger.lift(150.0, 300.0);
    assert_eq!(ui.get_clicks(), 2);
    assert!(!ui.get_hovered());
}

/// Одно движение сразу на большое расстояние (кадры склеились) — не нажатие.
#[test]
fn jump_between_press_and_release_is_not_a_tap() {
    let ui = lists();
    let finger = Finger(&ui);
    finger.drag(16, &[(150.0, 300.0)]);
    finger.lift(150.0, 340.0);
    assert_eq!(ui.get_clicks(), 0);
}

/// Мышь: наведение и нажатие как в обычном Slint.
#[test]
fn mouse_still_hovers() {
    let ui = lists();
    let (position, button) = (LogicalPosition::new(150.0, 100.0), PointerEventButton::Left);
    ui.window().dispatch_event(WindowEvent::PointerMoved { position });
    assert!(ui.get_hovered());
    ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
    ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
    assert_eq!(ui.get_clicks(), 1);
}

/// Взмах вниз по плееру: жест ловит обработчик, боковое движение — вложенная карусель.
#[test]
fn swipe_down_handler() {
    let ui = lists();
    ui.set_swipe_on(true);
    let finger = Finger(&ui);
    finger.drag(16, &[(150.0, 50.0), (152.0, 62.0), (155.0, 120.0)]);
    finger.lift(155.0, 120.0);
    assert_eq!((ui.get_swipes(), ui.get_clicks()), (1, 0));
    finger.drag(16, &[(250.0, 50.0), (235.0, 57.0), (200.0, 70.0)]);
    finger.lift(200.0, 70.0);
    assert_eq!((ui.get_swipes(), ui.get_clicks()), (1, 0));
    assert!(ui.get_row_x() < -20.0);
}

fn send_touch(win: &slint::Window, phase: TouchPhase, x: f32, y: f32) {
    win.dispatch_event(WindowEvent::internal(InternalEvent::Touch {
        id: 0,
        position: i_slint_core::lengths::LogicalPoint::new(x, y),
        phase,
        event_time: None,
        history: Default::default(),
    }));
}

fn drag_window(win: &slint::Window, step: u64, points: &[(f32, f32)]) {
    send_touch(win, TouchPhase::Started, points[0].0, points[0].1);
    for (x, y) in &points[1..] {
        wait(step);
        send_touch(win, TouchPhase::Moved, *x, *y);
    }
    let last = points[points.len() - 1];
    send_touch(win, TouchPhase::Ended, last.0, last.1);
}

/// Мини-плеер на телефоне: жест вверх открывает плеер, жест влево переключает трек,
/// нажатия на полосу и кнопку паузы продолжают работать.
#[test]
fn mini_player_swipe_up_opens_and_swipe_left_skips() {
    use kamerton_app::ui::{AppWindow, Nav, Page, PageStatus, Player, Screen};
    use std::cell::Cell;
    use std::rc::Rc;

    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(390.0, 800.0));
    ui.global::<Nav>().set_screen(Screen::Home);
    ui.global::<Nav>().set_wide(false);
    ui.global::<Nav>().set_player_open(false);
    ui.global::<Page>().set_status(PageStatus::Ready);
    ui.global::<Player>().set_has_track(true);
    ui.global::<Player>().set_title("Track".into());
    ui.global::<Player>().set_artist("Artist".into());

    let opened = Rc::new(Cell::new(0));
    let skipped = Rc::new(Cell::new(0));
    let toggled = Rc::new(Cell::new(0));
    {
        let opened = opened.clone();
        let weak = ui.as_weak();
        ui.global::<Nav>().on_open_player(move |yes| {
            if yes {
                opened.set(opened.get() + 1);
            }
            if let Some(ui) = weak.upgrade() {
                ui.global::<Nav>().set_player_open(yes);
            }
        });
    }
    {
        let skipped = skipped.clone();
        ui.global::<Player>().on_next(move || skipped.set(skipped.get() + 1));
    }
    {
        let toggled = toggled.clone();
        ui.global::<Player>().on_toggle(move || toggled.set(toggled.get() + 1));
    }
    ui.show().unwrap();

    // Мини-плеер стоит в нижней панели над 48px вкладками (y ≈ 704).
    let mini_y = 704.0;
    // 1. Свайп вверх по центру мини-плеера -> открывает плеер, не переключает трек.
    drag_window(
        ui.window(),
        16,
        &[(160.0, mini_y), (160.0, mini_y - 20.0), (160.0, mini_y - 80.0), (160.0, mini_y - 160.0)],
    );
    assert_eq!((opened.get(), skipped.get(), toggled.get()), (1, 0, 0));
    // Закрываем плеер и даём анимации свернуться, чтобы проверить жест с кнопки справа.
    ui.global::<Nav>().set_player_open(false);
    wait(400);

    // 2. Свайп вверх прямо с кнопки паузы справа -> тоже открывает плеер, не жмёт паузу.
    drag_window(
        ui.window(),
        16,
        &[(350.0, mini_y), (350.0, mini_y - 20.0), (350.0, mini_y - 80.0), (350.0, mini_y - 160.0)],
    );
    assert_eq!((opened.get(), skipped.get(), toggled.get()), (2, 0, 0));
    ui.global::<Nav>().set_player_open(false);
    wait(400);

    // 3. Свайп влево по мини-плееру -> переключает на следующий трек, не открывает плеер.
    drag_window(ui.window(), 16, &[(220.0, mini_y), (190.0, mini_y), (140.0, mini_y), (80.0, mini_y)]);
    wait(200);
    assert_eq!((opened.get(), skipped.get(), toggled.get()), (2, 1, 0));
    wait(50);

    // 4. Короткий тап по кнопке паузы -> ставит на паузу.
    drag_window(ui.window(), 16, &[(350.0, mini_y), (350.0, mini_y)]);
    assert_eq!((opened.get(), skipped.get(), toggled.get()), (2, 1, 1));
}

/// Долгое нажатие на карточку/трек в списке открывает контекстное меню на телефоне
/// и не срабатывает как обычный клик при отпускании; скролл отменяет удержание.
#[test]
fn long_press_opens_context_menu_without_click_and_cancels_on_drag() {
    use kamerton_app::ui::{AppWindow, CardData, Nav, Page, PageStatus, Row, RowKind, Screen};
    use slint::{ModelRc, VecModel};
    use std::cell::Cell;
    use std::rc::Rc;

    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(390.0, 800.0));
    ui.global::<Nav>().set_screen(Screen::Library);
    ui.global::<Nav>().set_wide(false);
    ui.global::<Nav>().set_columns(2);
    ui.global::<Page>().set_status(PageStatus::Ready);

    let card = |key| CardData { key, title: "Album".into(), info: "Artist".into(), cover: 0, round: false, fresh: false };
    let mut rows = Vec::new();
    for i in 0..8 {
        let mut r = Row::default();
        r.kind = RowKind::Cards;
        r.cards = ModelRc::new(VecModel::from(vec![card(i * 2 + 1), card(i * 2 + 2)]));
        rows.push(r);
    }
    ui.global::<Page>().set_rows(ModelRc::new(VecModel::from(rows)));

    let opened = Rc::new(Cell::new(0));
    let menu_key = Rc::new(Cell::new(-1));
    let haptics = Rc::new(Cell::new(0));
    {
        let opened = opened.clone();
        ui.global::<Page>().on_open_card(move |_| opened.set(opened.get() + 1));
    }
    {
        let menu_key = menu_key.clone();
        ui.global::<Page>().on_card_menu(move |key, _, _| menu_key.set(key));
    }
    {
        let haptics = haptics.clone();
        ui.global::<Nav>().on_haptic(move || haptics.set(haptics.get() + 1));
    }
    ui.show().unwrap();

    // Карточка в первой строке Library (под шапкой ~140px).
    let (cx, cy) = (90.0, 220.0);

    // 1. Зажатие без движения: 100мс задержка Flickable + 380мс таймер удержания.
    send_touch(ui.window(), TouchPhase::Started, cx, cy);
    wait(120);
    assert_eq!(menu_key.get(), -1, "меню не должно открываться слишком рано");
    wait(420);
    assert_eq!(menu_key.get(), 1, "долгое нажатие должно открыть меню карточки");
    assert_eq!(haptics.get(), 1, "должен сработать тактильный отклик");
    send_touch(ui.window(), TouchPhase::Ended, cx, cy);
    assert_eq!(opened.get(), 0, "отпускание после долгого нажатия не должно открывать карточку");

    // 2. Скролл вверх отменяет долгое нажатие.
    menu_key.set(-1);
    send_touch(ui.window(), TouchPhase::Started, cx, cy);
    wait(120);
    send_touch(ui.window(), TouchPhase::Moved, cx, cy - 30.0);
    wait(450);
    send_touch(ui.window(), TouchPhase::Ended, cx, cy - 30.0);
    assert_eq!(menu_key.get(), -1, "при скролле меню не открывается");
    assert_eq!(opened.get(), 0, "скролл не считается кликом");
}

/// Прозрачный контейнер (`opacity == 0`) не просит offscreen-слой в GPU-рендере.
#[test]
fn zero_opacity_does_not_need_layer() {
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::items::Opacity;
    use i_slint_core::window::WindowInner;

    slint::slint! {
        #[edition = "1.19"]
        export component Invisible inherits Window {
            width: 100px;
            height: 100px;
            Rectangle {
                background: blue;
                opacity: 0.0;
                Rectangle {
                    width: 20px;
                    height: 20px;
                    background: red;
                }
            }
        }
    }

    i_slint_backend_testing::init_no_event_loop();
    let ui = Invisible::new().unwrap();
    ui.show().unwrap();
    let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
    fn find_opacity(item: ItemRc) -> Option<ItemRc> {
        if item.downcast::<Opacity>().is_some() {
            return Some(item);
        }
        let mut child = item.first_child();
        while let Some(c) = child {
            let next = c.next_sibling();
            if let Some(found) = find_opacity(c) {
                return Some(found);
            }
            child = next;
        }
        None
    }
    let opacity_rc = find_opacity(root).expect("Opacity item exists");
    assert!(!Opacity::need_layer(&opacity_rc, 0.0));
    assert!(!Opacity::need_layer(&opacity_rc, 1.0));
    assert!(Opacity::need_layer(&opacity_rc, 0.5));
}

/// Даже одиночное быстрое движение пальца сразу двигает вложенную карусель без потери первого кадра.
#[test]
fn single_move_quick_flick_scrolls_nested_carousel() {
    let ui = lists();
    let finger = Finger(&ui);
    finger.send(TouchPhase::Started, 250.0, 100.0);
    wait(16);
    finger.send(TouchPhase::Moved, 210.0, 101.0);
    assert!(ui.get_row_x() < -20.0, "карусель должна поехать с первого же Move: {}", ui.get_row_x());
    finger.lift(210.0, 101.0);
    assert_eq!(ui.get_clicks(), 0);
}

/// Если палец полежал на карусели дольше 500 мс и потом потянул — карусель всё равно едет и не кликает.
#[test]
fn touch_drag_after_long_pause_scrolls_without_click() {
    let ui = lists();
    let finger = Finger(&ui);
    finger.send(TouchPhase::Started, 250.0, 100.0);
    wait(650);
    finger.send(TouchPhase::Moved, 220.0, 101.0);
    wait(16);
    finger.send(TouchPhase::Moved, 160.0, 102.0);
    finger.lift(160.0, 102.0);
    assert!(ui.get_row_x() < -40.0, "карусель должна прокрутиться после паузы: {}", ui.get_row_x());
    assert_eq!(ui.get_clicks(), 0, "перетаскивание после паузы не должно нажимать трек");
}

/// Касание катящейся по инерции карусели останавливает её сразу при нажатии (без 100 мс задержки)
/// и не запускает трек под пальцем — ни при коротком тапе с микродрожанием, ни при удержании > 100 мс,
/// ни в медленном хвосте торможения; повторный тап по уже стоящей карусели открывает трек.
#[test]
fn tap_on_coasting_carousel_stops_scroll_without_click() {
    let ui = lists();
    let finger = Finger(&ui);
    // 1. Разгоняем карусель и проверяем мгновенную остановку при касании + короткий тап с микродрожанием.
    finger.drag(10, &[(260.0, 100.0), (220.0, 100.0), (160.0, 100.0), (80.0, 100.0)]);
    finger.lift(80.0, 100.0);
    wait(32);
    let moving_x = ui.get_row_x();
    wait(32);
    assert!(ui.get_row_x() < moving_x, "карусель должна ещё катиться по инерции");

    finger.send(TouchPhase::Started, 150.0, 100.0);
    let on_press_x = ui.get_row_x();
    // Карусель должна замирать сразу в момент касания, а не ехать дальше 100 мс.
    wait(30);
    assert_eq!(ui.get_row_x(), on_press_x, "карусель должна остановиться сразу при нажатии");
    // Микродрожание пальца (3 px) не должно ни кликать, ни заново запускать инерцию.
    finger.send(TouchPhase::Moved, 153.0, 101.0);
    wait(20);
    finger.lift(153.0, 101.0);
    assert_eq!(ui.get_clicks(), 0, "остановка катящейся карусели не должна запускать трек");
    assert_eq!(ui.get_row_x(), on_press_x, "микродрожание при остановке не должно двигать карусель");
    wait(100);
    assert_eq!(ui.get_row_x(), on_press_x, "после отпускания инерция не должна возобновляться");

    // 2. Повторный тап по уже остановившейся карусели открывает трек.
    finger.send(TouchPhase::Started, 150.0, 100.0);
    wait(40);
    finger.lift(150.0, 100.0);
    assert_eq!(ui.get_clicks(), 1, "тап по стоящей карусели должен открывать трек");

    // 3. Удержание пальца > 100 мс на катящейся карусели тоже не открывает трек.
    finger.drag(10, &[(260.0, 100.0), (220.0, 100.0), (160.0, 100.0), (80.0, 100.0)]);
    finger.lift(80.0, 100.0);
    wait(60);
    finger.send(TouchPhase::Started, 150.0, 100.0);
    let held_x = ui.get_row_x();
    wait(150);
    finger.lift(150.0, 100.0);
    assert_eq!(ui.get_clicks(), 1, "удержание при остановке не должно открывать трек");
    assert_eq!(ui.get_row_x(), held_x, "карусель должна оставаться на месте");

    // 4. Медленный хвост торможения: карусель ещё заметно ползёт, но уже медленно — касание всё равно только останавливает.
    finger.drag(16, &[(240.0, 100.0), (220.0, 100.0), (195.0, 100.0)]);
    finger.lift(195.0, 100.0);
    // Ждём, пока скорость упадёт к хвосту, но движение ещё не закончилось.
    let mut prev = ui.get_row_x();
    let mut tail = false;
    for _ in 0..30 {
        wait(25);
        let cur = ui.get_row_x();
        let delta = (cur - prev).abs();
        prev = cur;
        // 0.1..0.5 px за 25 мс ≈ 4..20 px/s — ниже старого порога 25 px/s, но ещё движется.
        if delta > 0.1 && delta < 0.55 {
            tail = true;
            break;
        }
    }
    assert!(tail, "должны были поймать медленный хвост торможения");
    finger.send(TouchPhase::Started, 150.0, 100.0);
    wait(40);
    finger.lift(150.0, 100.0);
    assert_eq!(ui.get_clicks(), 1, "остановка в хвосте торможения не должна открывать трек");
}

/// После остановки катящейся карусели тем же пальцем можно сразу потянуть её дальше вбок или прокрутить страницу вниз.
#[test]
fn stopping_coasting_carousel_still_allows_immediate_drag() {
    let ui = lists();
    let finger = Finger(&ui);
    // 1. Остановить карусель и тем же пальцем докрутить её влево.
    finger.drag(10, &[(260.0, 100.0), (220.0, 100.0), (160.0, 100.0), (80.0, 100.0)]);
    finger.lift(80.0, 100.0);
    wait(40);
    finger.send(TouchPhase::Started, 220.0, 100.0);
    let stopped_x = ui.get_row_x();
    wait(16);
    finger.send(TouchPhase::Moved, 180.0, 101.0);
    wait(16);
    finger.send(TouchPhase::Moved, 140.0, 102.0);
    finger.lift(140.0, 102.0);
    assert!(ui.get_row_x() < stopped_x - 30.0, "карусель должна поехать дальше: {} -> {}", stopped_x, ui.get_row_x());
    assert_eq!(ui.get_clicks(), 0);

    // 2. Остановить карусель и тем же пальцем прокрутить страницу вертикально.
    wait(40);
    finger.send(TouchPhase::Started, 150.0, 180.0);
    wait(16);
    finger.send(TouchPhase::Moved, 151.0, 150.0);
    wait(16);
    finger.send(TouchPhase::Moved, 152.0, 100.0);
    finger.lift(152.0, 100.0);
    assert!(ui.get_page_y() < -30.0, "страница должна прокрутиться вертикально: {}", ui.get_page_y());
    assert_eq!(ui.get_clicks(), 0);
}

/// Сдвиг пальца по некрутящейся строке (например, вбок по обычному треку) не превращается в клик.
#[test]
fn horizontal_drag_on_vertical_list_never_clicks() {
    let ui = lists();
    let finger = Finger(&ui);
    // below — TouchArea внутри вертикального page (горизонтальной карусели там нет).
    finger.send(TouchPhase::Started, 200.0, 300.0);
    wait(120);
    finger.send(TouchPhase::Moved, 140.0, 301.0);
    wait(16);
    finger.lift(140.0, 301.0);
    assert_eq!(ui.get_clicks(), 0, "горизонтальный сдвиг пальца не должен запускать трек");
}

/// Разогнать страницу и дать ей немного прокатиться.
fn coast_page(finger: &Finger) {
    finger.drag(10, &[(150.0, 380.0), (150.0, 370.0), (150.0, 355.0), (150.0, 340.0)]);
    finger.lift(150.0, 340.0);
    wait(32);
}

/// Страница ещё катится, а палец уже ведёт карусель вбок: страница встаёт, карусель едет.
#[test]
fn sideways_swipe_on_coasting_page_moves_carousel() {
    let ui = lists();
    let finger = Finger(&ui);
    coast_page(&finger);
    let before = ui.get_page_y();
    wait(16);
    assert!(ui.get_page_y() < before, "страница должна ещё катиться");
    finger.send(TouchPhase::Started, 250.0, 80.0);
    let caught = ui.get_page_y();
    for x in [246.0, 236.0, 200.0, 150.0] {
        wait(10);
        finger.send(TouchPhase::Moved, x, 82.0);
    }
    assert!(ui.get_row_x() < -60.0, "карусель: {}", ui.get_row_x());
    finger.lift(150.0, 82.0);
    wait(100);
    assert_eq!(ui.get_page_y(), caught, "страница должна стоять");
    assert_eq!(ui.get_clicks(), 0);
}

/// Касание катящейся страницы без сдвига её только останавливает; вниз тянется сразу.
#[test]
fn catching_coasting_page_never_clicks_and_drags_at_once() {
    let ui = lists();
    let finger = Finger(&ui);
    coast_page(&finger);
    finger.send(TouchPhase::Started, 150.0, 80.0);
    wait(700);
    assert!(!ui.get_pressed());
    finger.lift(150.0, 80.0);
    assert_eq!(ui.get_clicks(), 0);

    coast_page(&finger);
    finger.send(TouchPhase::Started, 150.0, 300.0);
    let caught = ui.get_page_y();
    wait(10);
    finger.send(TouchPhase::Moved, 151.0, 295.0);
    assert_eq!(ui.get_page_y(), caught - 5.0, "пойманная страница идёт за пальцем без мёртвого хода");
    finger.lift(151.0, 295.0);
    assert_eq!(ui.get_clicks(), 0);
}

/// Пойманная карусель идёт за пальцем с первых пикселей.
#[test]
fn caught_carousel_follows_without_dead_zone() {
    let ui = lists();
    let finger = Finger(&ui);
    finger.drag(10, &[(260.0, 100.0), (220.0, 100.0), (160.0, 100.0), (80.0, 100.0)]);
    finger.lift(80.0, 100.0);
    wait(40);
    finger.send(TouchPhase::Started, 220.0, 100.0);
    let caught = ui.get_row_x();
    wait(10);
    finger.send(TouchPhase::Moved, 215.0, 101.0);
    assert_eq!(ui.get_row_x(), caught - 5.0);
    finger.lift(215.0, 101.0);
}

/// Главная с полкой карточек и полкой треков, телефон 390×800.
fn home() -> kamerton_app::ui::AppWindow {
    use kamerton_app::ui::{AppWindow, CardData, Nav, Page, PageStatus, Row, RowKind, Screen, TrackData};
    use slint::{ModelRc, VecModel};

    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(390.0, 800.0));
    ui.global::<Nav>().set_screen(Screen::Home);
    ui.global::<Nav>().set_wide(false);
    ui.global::<Page>().set_status(PageStatus::Ready);
    let cards: Vec<_> = (0..12)
        .map(|i| CardData { key: i + 1, title: format!("Card{i}").into(), info: "Info".into(), cover: 0, round: false, fresh: false })
        .collect();
    let tracks: Vec<_> = (0..16)
        .map(|i| {
            let mut t = TrackData::default();
            t.index = i;
            t.id = format!("id{i}").into();
            t.title = format!("Track{i}").into();
            t.artist = "Artist".into();
            t
        })
        .collect();
    let mut shelf = Row::default();
    shelf.kind = RowKind::CardCarousel;
    shelf.cards = ModelRc::new(VecModel::from(cards));
    let mut quick = Row::default();
    quick.kind = RowKind::TrackCarousel;
    quick.tracks = ModelRc::new(VecModel::from(tracks));
    ui.global::<Page>().set_rows(ModelRc::new(VecModel::from(vec![shelf, quick])));
    ui.show().unwrap();
    ui
}

/// Где по горизонтали стоит карточка или трек с таким названием (и по вертикали её середина).
fn place(ui: &kamerton_app::ui::AppWindow, title: &str) -> (f32, f32) {
    let start = format!("{title}, ");
    let (x, y, _) = locate(ui, |label| label.starts_with(&start)).unwrap_or_else(|| panic!("нет «{title}»"));
    (x, y)
}

/// Левый край, середина по высоте и ширина первого элемента с подходящим доступным названием.
fn locate(ui: &kamerton_app::ui::AppWindow, matches: impl Fn(&str) -> bool) -> Option<(f32, f32, f32)> {
    use i_slint_core::accessibility::AccessibleStringProperty;
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::window::WindowInner;

    fn find(item: ItemRc, matches: &dyn Fn(&str) -> bool) -> Option<ItemRc> {
        if item.accessible_string_property(AccessibleStringProperty::Label).is_some_and(|l| matches(&l)) {
            return Some(item);
        }
        let mut child = item.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            if let Some(found) = find(c, matches) {
                return Some(found);
            }
        }
        None
    }
    let item = find(ItemRc::new_root(WindowInner::from_pub(ui.window()).component()), &matches)?;
    let geometry = item.geometry();
    let origin = item.map_to_window(geometry.origin);
    Some((origin.x, origin.y + geometry.height() / 2.0, geometry.width()))
}

/// Отпустить палец после точек и дождаться остановки.
fn swipe(ui: &kamerton_app::ui::AppWindow, step: u64, y: f32, xs: &[f32]) {
    let points: Vec<_> = xs.iter().map(|x| (*x, y)).collect();
    drag_window(ui.window(), step, &points);
    wait_still();
}

fn wait_still() {
    for _ in 0..300 {
        wait(16);
    }
}

/// Полка треков: любой взмах листает ровно на один столбец, медленный сдвиг возвращается к ближнему.
#[test]
fn track_carousel_turns_one_column_per_swipe() {
    let ui = home();
    let (left, y) = place(&ui, "Track0");
    let at_column = |n: i32| {
        let x = place(&ui, &format!("Track{}", n * 4)).0;
        assert!((x - left).abs() < 0.6, "столбец {n} стоит на {x}, а должен на {left}");
    };
    // Короткий быстрый взмах.
    swipe(&ui, 10, y, &[300.0, 285.0, 265.0, 245.0]);
    at_column(1);
    // Очень сильный взмах — тоже один столбец.
    swipe(&ui, 8, y, &[370.0, 290.0, 180.0, 60.0]);
    at_column(2);
    // Назад.
    swipe(&ui, 10, y, &[100.0, 120.0, 150.0]);
    at_column(1);
    // Медленно сдвинули меньше чем на половину и отпустили: вернулась.
    swipe(&ui, 200, y, &[300.0, 280.0, 250.0, 220.0, 219.0, 219.0]);
    at_column(1);
    // Больше половины: перешла дальше.
    swipe(&ui, 200, y, &[360.0, 300.0, 200.0, 110.0, 109.0, 109.0]);
    at_column(2);
    // За край не уезжает.
    swipe(&ui, 10, y, &[360.0, 300.0, 200.0]);
    swipe(&ui, 10, y, &[360.0, 300.0, 200.0]);
    let end = place(&ui, "Track12").0;
    assert!(end >= left && end < 390.0, "последний столбец на {end}");
}

/// Поймали полку треков на полпути и отпустили: не остаётся между столбцами.
#[test]
fn caught_track_carousel_finishes_at_column() {
    let ui = home();
    let (left, y) = place(&ui, "Track0");
    drag_window(ui.window(), 10, &[(300.0, y), (285.0, y), (265.0, y), (245.0, y)]);
    wait(60);
    let caught = place(&ui, "Track4").0;
    assert!(caught > left + 5.0, "ещё должна ехать: {caught}");
    send_touch(ui.window(), TouchPhase::Started, 200.0, y);
    wait(200);
    send_touch(ui.window(), TouchPhase::Ended, 200.0, y);
    wait_still();
    let aligned = ["Track0", "Track4"].iter().any(|t| (place(&ui, t).0 - left).abs() < 0.6);
    assert!(aligned, "осталась между столбцами: {}", place(&ui, "Track4").0);
}

/// Полка карточек: взмах прокручивает сразу несколько и останавливается ровно на карточке,
/// без рывка в конце и без отката назад.
#[test]
fn card_carousel_glides_to_a_card() {
    let ui = home();
    let (left, y) = place(&ui, "Card0");
    drag_window(ui.window(), 16, &[(350.0, y), (335.0, y), (315.0, y), (290.0, y)]);
    let mut previous = place(&ui, "Card0").0;
    let mut last_step = f32::MAX;
    for _ in 0..300 {
        wait(16);
        let now = place(&ui, "Card0").0;
        let step = previous - now;
        assert!(step >= -0.01, "поехала назад на {step}");
        assert!(step <= last_step + 1.0, "рывок: шаг {step} после {last_step}");
        (previous, last_step) = (now, step);
    }
    let columns = (left - previous) / 158.0;
    assert!(columns > 1.5, "проехала всего {columns}");
    assert!((columns - columns.round()).abs() < 0.01, "остановилась на {columns} карточки");
}

/// Переход между страницами доигрывает до конца и перестаёт просить кадры, повторный начинается заново.
#[test]
fn page_turn_runs_once_and_stops() {
    use kamerton_app::ui::{Nav, Turn};
    let ui = home();
    wait_still();
    let (x, y) = place(&ui, "Card0");
    let nav = ui.global::<Nav>();
    nav.invoke_begin_turn(Turn::Right);
    assert!(nav.get_turning() && nav.get_turn_t() == 0.0);
    // Долгий первый кадр не съедает начало.
    wait(400);
    wait(16);
    assert!(nav.get_turn_t() < 0.5, "переход проскочил: {}", nav.get_turn_t());
    assert!(place(&ui, "Card0").0 > x + 5.0, "страница едет справа");
    for _ in 0..40 {
        wait(16);
    }
    assert!(!nav.get_turning());
    assert_eq!(place(&ui, "Card0"), (x, y));
    nav.invoke_begin_turn(Turn::Forward);
    assert!(nav.get_turn_t() == 0.0);
}

/// Строки провайдеров текстов в настройках на узком экране не наезжают друг на друга при переносе описания.
#[test]
fn lyrics_provider_rows_do_not_overlap_on_phone() {
    use i_slint_core::accessibility::AccessibleStringProperty;
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::window::WindowInner;
    use kamerton_app::ui::{AppWindow, LyricsProviderRow, Nav, Screen, Settings};
    use slint::{ModelRc, VecModel};

    fn find(item: ItemRc, exact: &str) -> Option<ItemRc> {
        if item.accessible_string_property(AccessibleStringProperty::Label).is_some_and(|l| l == exact) {
            return Some(item);
        }
        let mut child = item.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            if let Some(found) = find(c, exact) {
                return Some(found);
            }
        }
        None
    }

    fn max_descendant_bottom(item: &ItemRc) -> f32 {
        let mut max_b = item.map_to_window(item.geometry().origin).y + item.geometry().height();
        let mut child = item.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            max_b = max_b.max(max_descendant_bottom(&c));
        }
        max_b
    }

    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(360.0, 900.0));
    ui.global::<Nav>().set_screen(Screen::Settings);
    ui.global::<Nav>().set_wide(false);
    let settings = ui.global::<Settings>();
    settings.set_has_lyrics(true);
    settings.set_words(true);
    let rows = vec![
        LyricsProviderRow {
            id: "service".into(),
            name: "Сервис".into(),
            info: "Встроенные тексты из активного музыкального сервиса".into(),
            enabled: true,
        },
        LyricsProviderRow {
            id: "lrclib".into(),
            name: "LRCLIB".into(),
            info: "lrclib.net — открытая база текстов".into(),
            enabled: true,
        },
        LyricsProviderRow {
            id: "simpmusic".into(),
            name: "SimpMusic".into(),
            info: "api-lyrics.simpmusic.org — открытая база Live-текстов".into(),
            enabled: true,
        },
        LyricsProviderRow {
            id: "karalyr".into(),
            name: "Karalyr".into(),
            info: "karalyr.com — открытая база Live-текстов".into(),
            enabled: true,
        },
        LyricsProviderRow {
            id: "kugou".into(),
            name: "KuGou".into(),
            info: "lyrics.kugou.com — крупная база Live-текстов".into(),
            enabled: true,
        },
        LyricsProviderRow {
            id: "netease".into(),
            name: "NetEase".into(),
            info: "music.163.com — уходят только название и исполнитель".into(),
            enabled: true,
        },
    ];
    settings.set_lyrics_providers(ModelRc::new(VecModel::from(rows)));
    ui.show().unwrap();
    wait(32);

    let root = ItemRc::new(WindowInner::from_pub(ui.window()).component(), 0);
    let names = ["Сервис", "LRCLIB", "SimpMusic", "Karalyr", "KuGou", "NetEase"];
    let mut prev_bottom = f32::NEG_INFINITY;
    for name in names {
        let item = find(root.clone(), name).unwrap_or_else(|| panic!("не найдена строка {name}"));
        let top = item.map_to_window(item.geometry().origin).y;
        let box_bottom = top + item.geometry().height();
        let content_bottom = max_descendant_bottom(&item);
        assert!(
            top >= prev_bottom - 0.5,
            "строка {name} наехала на предыдущую: top={top}, prev_bottom={prev_bottom}"
        );
        assert!(
            content_bottom <= box_bottom + 1.0,
            "текст в строке {name} вылез за её границы: content_bottom={content_bottom}, box_bottom={box_bottom}"
        );
        prev_bottom = box_bottom.max(content_bottom);
    }
}

/// Кнопки в шапке плейлиста/артиста не обрезаются справа на узком десктопе с боковым плеером.
#[test]
fn header_buttons_do_not_clip_at_narrow_desktop_width() {
    use i_slint_core::accessibility::AccessibleStringProperty;
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::window::WindowInner;
    use kamerton_app::ui::{AppWindow, Nav, Page, PageStatus, Row, RowKind, Screen, Strings};
    use slint::{ModelRc, VecModel};

    fn find(item: ItemRc, exact: &str) -> Option<ItemRc> {
        if item.accessible_string_property(AccessibleStringProperty::Label).is_some_and(|l| l == exact) {
            return Some(item);
        }
        let mut child = item.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            if let Some(found) = find(c, exact) {
                return Some(found);
            }
        }
        None
    }

    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    // 1080px с открытым боковым плеером (396px) и сайдбаром (212px) → самая узкая ширина центральной колонки.
    ui.window().set_size(slint::LogicalSize::new(1080.0, 800.0));
    ui.global::<Nav>().set_wide(true);
    ui.global::<Nav>().set_side_player(true);
    ui.global::<Nav>().set_screen(Screen::Collection);
    let strings = ui.global::<Strings>();
    strings.set_action_listen("Слушать".into());
    strings.set_action_shuffle_play("Слушать вперемешку".into());
    strings.set_action_radio_start("Запустить радио".into());
    strings.set_action_download("Скачать".into());
    strings.set_action_pin("Закрепить".into());
    strings.set_action_block_artist("Не играть этого исполнителя".into());

    let page = ui.global::<Page>();
    page.set_status(PageStatus::Ready);
    page.set_can_radio(true);
    page.set_can_download(true);
    let mut header = Row::default();
    header.kind = RowKind::Header;
    header.title = "Шмали".into();
    header.info = "Плейлист • Доступ по ссылке • 2026".into();
    header.index = 1;
    header.flag = true;
    header.round = true;
    page.set_rows(ModelRc::new(VecModel::from(vec![header])));
    ui.show().unwrap();
    wait(32);

    let root = ItemRc::new(WindowInner::from_pub(ui.window()).component(), 0);
    // Правая граница центральной области при боковом плеере 396px.
    let center_right = 1080.0 - 396.0;
    for label in ["Слушать", "Слушать вперемешку", "Запустить радио", "Скачать", "Закрепить", "Не играть этого исполнителя"] {
        let item = find(root.clone(), label).unwrap_or_else(|| panic!("не найдена кнопка {label}"));
        let right = item.map_to_window(item.geometry().origin).x + item.geometry().width();
        assert!(right <= center_right, "кнопка «{label}» обрезается справа: right={right} > {center_right}");
    }
}

/// Смена трека: старое помнится до конца движения, потом всё останавливается.
#[test]
fn track_swap_keeps_the_old_one_until_the_end() {
    use kamerton_app::ui::{Player, Swap};
    let ui = home();
    let (player, swap) = (ui.global::<Player>(), ui.global::<Swap>());
    player.set_has_track(true);
    player.set_title("Старый".into());
    player.set_cover(7);
    wait_still();
    assert!(!swap.get_running() && swap.get_t() == 1.0);
    swap.invoke_begin(true);
    player.set_title("Новый".into());
    player.set_cover(8);
    assert_eq!((swap.get_title().as_str(), swap.get_cover(), swap.get_side()), ("Старый", 7, -1));
    assert_eq!(swap.get_t(), 0.0);
    for _ in 0..40 {
        wait(16);
    }
    assert!(!swap.get_running() && swap.get_t() == 1.0 && swap.get_come() == 1.0);
}

/// Строки текста проступают сверху вниз и в конце все на месте.
#[test]
fn lyrics_lines_appear_one_after_another() {
    use i_slint_core::accessibility::AccessibleStringProperty;
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::window::WindowInner;
    use kamerton_app::ui::{AppWindow, LyricLineItem, LyricsState, Nav, Page, PageStatus, Player, Screen};
    use slint::{ModelRc, VecModel};

    fn top(item: ItemRc, label: &str) -> Option<f32> {
        if item.accessible_string_property(AccessibleStringProperty::Label).is_some_and(|l| l == label) {
            return Some(item.map_to_window(item.geometry().origin).y);
        }
        let mut child = item.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            if let Some(found) = top(c, label) {
                return Some(found);
            }
        }
        None
    }

    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1400.0, 900.0));
    ui.global::<Nav>().set_screen(Screen::Home);
    ui.global::<Nav>().set_wide(true);
    ui.global::<Nav>().set_side_player(true);
    ui.global::<Page>().set_status(PageStatus::Ready);
    let player = ui.global::<Player>();
    player.set_has_track(true);
    player.set_lyrics_state(LyricsState::Loading);
    ui.show().unwrap();
    wait(700);

    let lines: Vec<LyricLineItem> = (0..5)
        .map(|i| LyricLineItem {
            text: format!("Строка {i}").into(),
            at_ms: i * 5000,
            next_at_ms: (i + 1) * 5000,
            has_words: false,
        })
        .collect();
    player.set_lyrics(ModelRc::new(VecModel::from(lines)));
    player.set_lyrics_state(LyricsState::Synced);
    player.set_lyrics_stamp(1);
    let at = |i: i32| {
        let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
        top(root, &format!("Строка {i}")).unwrap_or_else(|| panic!("нет строки {i}"))
    };
    for _ in 0..12 {
        wait(16);
    }
    let early: Vec<f32> = (0..5).map(at).collect();
    for _ in 0..80 {
        wait(16);
    }
    let late: Vec<f32> = (0..5).map(at).collect();
    let left: Vec<f32> = early.iter().zip(&late).map(|(a, b)| a - b).collect();
    assert!(left[0] < left[1] && left[1] < left[2] && left[2] < left[4], "по очереди: {left:?}");
    assert!((left[4] - 22.0).abs() < 1.0, "последняя ещё не тронулась: {left:?}");
}

/// Прямоугольник элемента с такой подписью в окне: верх и низ.
fn span(ui: &kamerton_app::ui::AppWindow, label: &str) -> (f32, f32) {
    use i_slint_core::accessibility::AccessibleStringProperty;
    use i_slint_core::item_tree::ItemRc;
    fn find(item: ItemRc, label: &str) -> Option<ItemRc> {
        if item.accessible_string_property(AccessibleStringProperty::Label).is_some_and(|l| l == label) {
            return Some(item);
        }
        let mut child = item.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            if let Some(found) = find(c, label) {
                return Some(found);
            }
        }
        None
    }
    let root = ItemRc::new_root(i_slint_core::window::WindowInner::from_pub(ui.window()).component());
    let item = find(root, label).unwrap_or_else(|| panic!("нет «{label}»"));
    let geometry = item.geometry();
    let top = item.map_to_window(geometry.origin).y;
    (top, top + geometry.height())
}

/// Длинная строка текста переносится и раздвигает соседей, а не ложится на них.
#[test]
fn wrapped_lyrics_lines_do_not_overlap() {
    use kamerton_app::ui::{LyricLineItem, LyricsState, Nav, Player};
    use slint::{ModelRc, VecModel};
    let ui = home();
    ui.global::<Nav>().set_player_open(true);
    ui.global::<Nav>().set_lyrics_expanded(true);
    let player = ui.global::<Player>();
    player.set_has_track(true);
    let lines: Vec<String> = (0..4).map(|i| format!("{i} {}", "очень длинная строка песни ".repeat(4))).collect();
    let items: Vec<LyricLineItem> = lines
        .iter()
        .enumerate()
        .map(|(i, text)| LyricLineItem {
            text: text.into(),
            at_ms: i as i32 * 5000,
            next_at_ms: (i as i32 + 1) * 5000,
            has_words: false,
        })
        .collect();
    player.set_lyrics(ModelRc::new(VecModel::from(items)));
    player.set_lyrics_state(LyricsState::Synced);
    player.set_lyrics_stamp(1);
    for _ in 0..100 {
        wait(16);
    }
    for pair in lines.windows(2) {
        let (above, below) = (span(&ui, &pair[0]), span(&ui, &pair[1]));
        assert!(above.1 - above.0 > 30.0, "строка должна перенестись: {above:?}");
        assert!(below.0 >= above.1, "строки наехали: {above:?} {below:?}");
    }
}

/// Пословная лирика переносится без наезда строк и не вылезает за ширину экрана.
#[test]
fn word_synced_lyrics_wrap_without_overlap() {
    use kamerton_app::ui::{LyricLineItem, LyricWordItem, LyricWordRow, LyricWrapped, LyricsState, Nav, Player};
    use kamerton_core::{LyricLine, LyricWord};
    use slint::{ModelRc, VecModel};

    let ui = home();
    ui.global::<Nav>().set_player_open(true);
    ui.global::<Nav>().set_lyrics_expanded(true);
    let player = ui.global::<Player>();
    player.set_has_track(true);
    player.set_playing(true);

    let make_line = |idx: u64| {
        let base = idx * 4_000;
        let tag = format!("Строка{idx}");
        let texts = [tag.as_str(), "я", "ношу", "на", "себе", "чёлку", "эмо", "готы", "два", "ноль"];
        let words: Vec<LyricWord> = texts
            .iter()
            .enumerate()
            .map(|(w, &t)| LyricWord {
                at_ms: base + w as u64 * 350,
                end_ms: Some(base + (w as u64 + 1) * 350),
                text: t.into(),
                join_next: false,
            })
            .collect();
        LyricLine { at_ms: Some(base), text: texts.join(" "), words }
    };
    let stored = std::rc::Rc::new(vec![make_line(0), make_line(1), make_line(2)]);
    let wrapped_labels = std::rc::Rc::new(std::cell::RefCell::new(vec![String::new(); 3]));
    let active_rows_built = std::rc::Rc::new(std::cell::RefCell::new(Vec::<i32>::new()));
    let stored_cb = stored.clone();
    let labels_cb = wrapped_labels.clone();
    let active_cb = active_rows_built.clone();
    player.on_wrap_lyric_line(move |_stamp, line_idx, width_px, font_size_px, want_rows| {
        let Some(line) = usize::try_from(line_idx).ok().and_then(|i| stored_cb.get(i)) else {
            return LyricWrapped::default();
        };
        let (text, rows) = kamerton_app::lyrics::wrap_words(line, width_px, font_size_px, want_rows);
        labels_cb.borrow_mut()[line_idx as usize] = text.clone();
        if want_rows && !rows.is_empty() {
            active_cb.borrow_mut().push(line_idx);
        }
        let rows: Vec<LyricWordRow> = rows
            .into_iter()
            .map(|row| {
                let words: Vec<LyricWordItem> = row
                    .into_iter()
                    .map(|(t, space, a, e)| LyricWordItem { unit: 0, text: t.into(), space, at_ms: a, end_ms: e })
                    .collect();
                LyricWordRow { words: ModelRc::new(VecModel::from(words)) }
            })
            .collect();
        LyricWrapped { text: text.into(), rows: ModelRc::new(VecModel::from(rows)) }
    });

    let items: Vec<LyricLineItem> = stored
        .iter()
        .enumerate()
        .map(|(i, l)| LyricLineItem {
            text: l.text.as_str().into(),
            at_ms: l.at_ms.unwrap() as i32,
            next_at_ms: stored.get(i + 1).and_then(|n| n.at_ms).map_or(i32::MAX, |ms| ms as i32),
            has_words: true,
        })
        .collect();
    player.set_has_word_lyrics(true);
    player.set_lyrics(ModelRc::new(VecModel::from(items)));
    player.set_lyrics_state(LyricsState::Synced);
    player.set_line(0);
    player.invoke_sync_lyrics_time(900);
    player.set_lyrics_stamp(1);
    for _ in 0..80 {
        wait(16);
    }

    let labels = wrapped_labels.borrow().clone();
    assert!(labels[0].contains('\n'), "длинная строка должна переноситься: {:?}", labels[0]);
    assert!(active_rows_built.borrow().contains(&0), "активная строка 0 должна рендериться пословно");
    let s0 = span(&ui, &labels[0]);
    let s1 = span(&ui, &labels[1]);
    assert!(s0.1 - s0.0 > 35.0, "активная пословная строка должна быть многострочной: {s0:?}");
    assert!(s1.0 >= s0.1, "соседние пословные строки наехали: {s0:?} {s1:?}");

    // Переходим на следующую строку — убеждаемся, что она тоже рендерится пословно без наезда.
    player.set_line(1);
    player.invoke_sync_lyrics_time(4_900);
    for _ in 0..40 {
        wait(16);
    }
    assert!(active_rows_built.borrow().contains(&1), "активная строка 1 должна рендериться пословно");
}

/// Большая карточка главной: при длинных названии и подписи кнопка стоит целиком и с отступом снизу.
#[test]
fn hero_button_keeps_its_margin() {
    use kamerton_app::ui::{Page, Row, RowKind, Strings};
    use slint::{ModelRc, VecModel};
    let ui = home();
    let hero = Row {
        kind: RowKind::Hero,
        index: 1,
        title: "Название в две длинные строки".into(),
        info: "Первый исполнитель, Второй исполнитель, Третий исполнитель, Четвёртый".into(),
        ..Row::default()
    };
    ui.global::<Strings>().set_action_listen("Слушать".into());
    ui.global::<Page>().set_rows(ModelRc::new(VecModel::from(vec![hero])));
    for width in [340.0, 360.0, 390.0, 430.0] {
        ui.window().set_size(slint::LogicalSize::new(width, 800.0));
        wait_still();
        let card = span(&ui, "Название в две длинные строки");
        let button = span(&ui, "Слушать");
        assert!(button.0 > card.0 && button.1 <= card.1 - 17.0, "{width}: {card:?} {button:?}");
    }
}

/// Вкладка «Статистика» на телефоне с выдуманными неделей и топом треков.
fn statistics() -> kamerton_app::ui::AppWindow {
    use kamerton_app::ui::{AppWindow, Nav, Page, PageStatus, Row, RowKind, Screen, Stats, StatsBar, StatsRank, Strings};
    use slint::{ModelRc, VecModel};

    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(360.0, 900.0));
    ui.global::<Nav>().set_screen(Screen::Stats);
    ui.global::<Nav>().set_wide(false);
    ui.global::<Page>().set_status(PageStatus::Ready);
    ui.global::<Strings>().set_stats_week("Week".into());
    let stats = ui.global::<Stats>();
    stats.set_period(1);
    stats.set_loudest(0);
    stats.set_loudest_title("Loudest".into());
    let bars: Vec<_> = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
        .iter()
        .map(|&day| StatsBar { share: 0.5, tick: day.into(), name: day.into(), value: "5 plays".into() })
        .collect();
    stats.set_bars(ModelRc::new(VecModel::from(bars)));
    let tracks: Vec<_> =
        (0..20).map(|i| StatsRank { index: i, title: format!("Top{i}").into(), count: "3".into(), ..Default::default() }).collect();
    stats.set_tracks(ModelRc::new(VecModel::from(tracks)));
    let rows: Vec<_> = [RowKind::StatsHead, RowKind::StatsFacts, RowKind::StatsChart, RowKind::StatsTops]
        .into_iter()
        .map(|kind| Row { kind, ..Default::default() })
        .collect();
    ui.global::<Page>().set_rows(ModelRc::new(VecModel::from(rows)));
    ui.show().unwrap();
    wait_still();
    ui
}

/// Середина элемента с точно таким названием.
fn center(ui: &kamerton_app::ui::AppWindow, label: &str) -> (f32, f32) {
    let (x, y, width) = locate(ui, |l| l == label).unwrap_or_else(|| panic!("нет «{label}»"));
    (x + width / 2.0, y)
}

fn tap(ui: &kamerton_app::ui::AppWindow, at: (f32, f32)) {
    drag_window(ui.window(), 16, &[at, at]);
    wait_still();
}

#[test]
fn stats_period_switches_by_tap() {
    use kamerton_app::ui::Stats;
    let ui = statistics();
    let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = asked.clone();
    ui.global::<Stats>().on_set_period(move |period| log.borrow_mut().push(period));
    tap(&ui, center(&ui, "Week"));
    assert_eq!(*asked.borrow(), [0]);
}

/// Касание столбика выводит над графиком его день вместо самого громкого.
#[test]
fn stats_bar_is_picked_by_tap() {
    let ui = statistics();
    center(&ui, "Loudest");
    tap(&ui, center(&ui, "Tue, 5 plays"));
    center(&ui, "Tue");
    assert!(locate(&ui, |l| l == "Loudest").is_none());
}

/// Палец ведёт вверх, начав со столбика: едет страница, день не выбирается.
#[test]
fn stats_page_scrolls_over_chart() {
    let ui = statistics();
    let (x, y) = center(&ui, "Tue, 5 plays");
    drag_window(ui.window(), 16, &[(x, y), (x, y - 12.0), (x, y - 60.0), (x, y - 140.0)]);
    wait_still();
    assert!(center(&ui, "Tue, 5 plays").1 < y - 60.0, "страница не уехала");
    center(&ui, "Loudest");
}
