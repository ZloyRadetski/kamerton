//! Вход и выход. Экраны описывает сервис, здесь только порядок вызовов.

use super::{Auth, CONFIRM_TIME, Controller, Entry, Msg, model::*};
use crate::ui::{LoginFieldKind, Screen};
use kamerton_core::{Command, Error, LoginField, LoginInput, LoginProgress, LoginStep, Result};
use tokio::task::AbortHandle;

pub(super) struct Flow {
    id: u64,
    service: String,
    step: Option<LoginStep>,
    /// Номер последней отправки: ответы на прежние не считаются.
    attempt: u64,
    pending: Option<AbortHandle>,
    error: Option<Error>,
    /// Растёт, когда поле надо очистить.
    reset: u32,
}

impl Flow {
    fn abort(&mut self) {
        if let Some(task) = self.pending.take() {
            task.abort();
        }
    }
}

impl Drop for Flow {
    fn drop(&mut self) {
        self.abort();
    }
}

impl Controller {
    /// Выбрать неподключённый сервис: если вход уже есть, просто перейти в него.
    pub(super) fn connect(&mut self, id: &str) {
        if matches!(self.auth.get(id), Some(Auth::In { .. })) {
            self.session.send(Command::Switch(id.to_owned()));
        } else {
            self.start_login(id);
        }
    }

    pub(super) fn start_login(&mut self, id: &str) {
        let Some(service) = self.session.service(id) else {
            return;
        };
        let flow = self.next_seq();
        let task = self.spawn(async move { Msg::LoginStarted(flow, service.login_start().await) });
        let reset = self.login.as_ref().map_or(0, |f| f.reset) + 1;
        self.menu = None;
        self.player_open = false;
        self.login = Some(Flow { id: flow, service: id.to_owned(), step: None, attempt: 0, pending: Some(task), error: None, reset });
    }

    pub(super) fn cancel_login(&mut self) {
        self.login = None;
    }

    pub(super) fn on_login_started(&mut self, flow: u64, result: Result<LoginStep>) {
        let Some(f) = self.login.as_mut().filter(|f| f.id == flow) else {
            return;
        };
        f.pending = None;
        match result {
            Ok(step) => self.set_step(step),
            Err(error) => f.error = Some(error),
        }
    }

    fn set_step(&mut self, step: LoginStep) {
        let Some(f) = &mut self.login else { return };
        let waits = step.waits;
        f.step = Some(step);
        f.error = None;
        f.reset += 1;
        if waits {
            self.send_input(LoginInput::Wait);
        }
    }

    pub(super) fn submit(&mut self, value: String) {
        let Some(f) = &self.login else { return };
        let Some(step) = &f.step else {
            // Первый шаг так и не пришёл: начинаем заново.
            let service = f.service.clone();
            self.start_login(&service);
            return;
        };
        let value = value.trim().to_owned();
        let input = match &step.field {
            Some(LoginField::File { .. }) if value.is_empty() && self.picker.is_some() => {
                let (flow, pick) = (f.id, self.picker.clone().expect("проверено выше"));
                self.spawn(async move { Msg::FilePicked(flow, pick().await) });
                return;
            }
            Some(_) if value.is_empty() && step.waits => LoginInput::Wait,
            Some(_) => LoginInput::Value(value),
            None if step.waits => LoginInput::Wait,
            None => LoginInput::Continue,
        };
        // Пока ждём ответа, повторное нажатие не шлёт то же самое.
        if f.pending.is_some() && !step.waits {
            return;
        }
        self.send_input(input);
    }

    fn send_input(&mut self, input: LoginInput) {
        let attempt = self.next_seq();
        let Some(f) = &mut self.login else { return };
        let (Some(step), Some(service)) = (f.step.as_ref().map(|s| s.id), self.session.service(&f.service)) else {
            return;
        };
        f.abort();
        f.attempt = attempt;
        f.error = None;
        let flow = f.id;
        let task = self.spawn(async move { Msg::LoginAnswer(flow, attempt, service.login_submit(step, input).await) });
        if let Some(f) = &mut self.login {
            f.pending = Some(task);
        }
    }

    pub(super) fn on_file(&mut self, flow: u64, path: Option<std::path::PathBuf>) {
        if self.login.as_ref().is_some_and(|f| f.id == flow)
            && let Some(path) = path
        {
            self.send_input(LoginInput::Value(path.to_string_lossy().into_owned()));
        }
    }

    pub(super) fn on_login_answer(&mut self, flow: u64, attempt: u64, result: Result<LoginProgress>) {
        let Some(f) = self.login.as_mut().filter(|f| f.id == flow && f.attempt == attempt) else {
            return;
        };
        f.pending = None;
        match result {
            Err(error) => f.error = Some(error),
            Ok(LoginProgress::Next(step)) => self.set_step(*step),
            Ok(LoginProgress::Done(state)) => {
                let service = f.service.clone();
                self.login = None;
                let Some(id) = self.session.service(&service).map(|s| s.info().id) else {
                    return;
                };
                self.auth.insert(id, state.into());
                self.pages.forget_service(id);
                if self.active.as_deref() == Some(id) {
                    // Повторный вход в тот же сервис: всё перечитываем.
                    self.reset_data();
                    self.ensure_loaded();
                    self.track_changed();
                } else {
                    self.stack = vec![Entry::new(Screen::Home)];
                    self.asked = Some(id.to_owned());
                    self.session.send(Command::Switch(id.to_owned()));
                    self.sync_active();
                    self.ensure_loaded();
                    self.track_changed();
                }
            }
        }
    }

    pub(super) fn logout(&mut self, id: String) {
        // Выход стирает данные аккаунта, поэтому просим нажать дважды.
        if self.confirm.as_ref().is_none_or(|c| c.0 != id) {
            let seq = self.next_seq();
            self.confirm = Some((id, seq));
            self.after(CONFIRM_TIME, Msg::ConfirmExpired(seq));
            return;
        }
        self.confirm = None;
        let Some(service) = self.session.service(&id) else {
            return;
        };
        self.spawn(async move {
            let result = service.logout().await;
            Msg::LoggedOut(id, result)
        });
    }

    pub(super) fn on_logged_out(&mut self, id: &str, result: Result<()>) {
        if let Err(error) = result {
            self.toast_error(error);
            return;
        }
        let Some(id) = self.session.service(id).map(|s| s.info().id) else {
            return;
        };
        self.auth.insert(id, Auth::Out);
        self.pages.forget_service(id);
        crate::covers::forget_saved();
        crate::motion::forget_saved();
        self.prefs.last.remove(id);
        self.prefs.recents.remove(id);
        self.forget_downloads(id);
        self.save();
        self.session.send(Command::Forget(id.to_owned()));
        if self.signed_in().is_empty() {
            self.stack = vec![Entry::new(Screen::Home)];
        }
        self.sync_active();
        self.settle();
    }

    pub(super) fn login_model(&self) -> LoginModel {
        let Some(f) = &self.login else {
            return LoginModel::default();
        };
        let service_name = self.session.service(&f.service).map(|s| s.info().name.to_owned()).unwrap_or_default();
        let failure = f.error.as_ref().map(Self::failure);
        let type_path = self.picker.is_none();
        let Some(step) = &f.step else {
            return LoginModel {
                title: if failure.is_some() {
                    "Не получилось начать вход".into()
                } else {
                    "Готовим вход…".into()
                },
                service_name,
                busy: f.pending.is_some(),
                action: "Повторить".into(),
                failure,
                reset: f.reset,
                ..LoginModel::default()
            };
        };
        let (field, field_label, placeholder) = match &step.field {
            None => (LoginFieldKind::None, "", ""),
            Some(LoginField::Text { label, placeholder }) => (LoginFieldKind::Text, label.as_str(), placeholder.as_str()),
            Some(LoginField::Secret { label, placeholder }) => (LoginFieldKind::Secret, label.as_str(), placeholder.as_str()),
            Some(LoginField::File { label }) => (LoginFieldKind::File, label.as_str(), "Путь к файлу"),
        };
        let (link_label, link_url) = step.link.clone().unwrap_or_default();
        LoginModel {
            service_name,
            busy: f.pending.is_some(),
            number: step.number as i32,
            total: step.total as i32,
            title: step.title.clone(),
            text: step.text.clone(),
            instructions: step.instructions.clone(),
            link_label,
            link_url,
            code: step.code.clone().unwrap_or_default(),
            field,
            field_label: field_label.to_owned(),
            placeholder: placeholder.to_owned(),
            note: step.note.clone().unwrap_or_default(),
            action: step.action.clone(),
            waits: step.waits,
            failure,
            type_path,
            reset: f.reset,
        }
    }
}
