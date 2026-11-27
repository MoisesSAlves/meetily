//! Gravação automática de chamadas do Microsoft Teams (Windows).
//!
//! O Windows registra, por aplicativo, quando o microfone está em uso em
//! HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone.
//! Cada entrada tem LastUsedTimeStart e LastUsedTimeStop. Enquanto o app está
//! usando o microfone, LastUsedTimeStop vale 0.
//!
//! Este módulo consulta esse registro a cada poucos segundos. Quando o Teams
//! abre o microfone (início de chamada), a gravação começa sozinha. Quando o
//! Teams solta o microfone por um tempo (fim da chamada), a gravação para.
//!
//! Regras:
//! - Só para gravações que este módulo iniciou. Gravação manual não é tocada.
//! - Se a pessoa parar a gravação no meio da chamada, ela não recomeça até a
//!   chamada terminar.
//! - Pode ser desligado com a variável de ambiente MEETILY_TEAMS_AUTORECORD=0.

use std::time::{Duration, Instant};

/// Tempo mínimo com o microfone do Teams aberto antes de iniciar a gravação.
/// Evita gravar o teste de áudio rápido da tela de entrada.
pub const START_DELAY: Duration = Duration::from_secs(5);

/// Tempo com o microfone do Teams fechado antes de parar a gravação.
/// Evita cortar a gravação em quedas rápidas de conexão ou troca de dispositivo.
pub const STOP_DELAY: Duration = Duration::from_secs(30);

/// Intervalo entre consultas ao registro.
pub const POLL_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Start,
    Stop,
}

/// Máquina de estados pura (sem dependência de Windows), testável em qualquer sistema.
#[derive(Debug, Default)]
pub struct Debouncer {
    in_call_since: Option<Instant>,
    idle_since: Option<Instant>,
    /// true depois que este módulo pediu para iniciar a gravação da chamada atual.
    auto_started: bool,
}

impl Debouncer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn auto_started(&self) -> bool {
        self.auto_started
    }

    /// `teams_mic_in_use`: o Teams está com o microfone aberto agora.
    /// `recording`: o Meetily está gravando agora.
    pub fn step(&mut self, teams_mic_in_use: bool, recording: bool, now: Instant) -> Action {
        if teams_mic_in_use {
            self.idle_since = None;
            let since = *self.in_call_since.get_or_insert(now);

            if self.auto_started || recording {
                // Já pedimos para gravar nesta chamada, ou existe uma gravação manual.
                return Action::None;
            }
            if now.duration_since(since) >= START_DELAY {
                self.auto_started = true;
                return Action::Start;
            }
            return Action::None;
        }

        // Microfone do Teams fechado.
        self.in_call_since = None;
        if !self.auto_started {
            return Action::None;
        }
        let since = *self.idle_since.get_or_insert(now);
        if now.duration_since(since) < STOP_DELAY {
            return Action::None;
        }

        // Chamada encerrada de fato.
        self.auto_started = false;
        self.idle_since = None;
        if recording {
            Action::Stop
        } else {
            // A pessoa já tinha parado manualmente. Só reinicia o estado.
            Action::None
        }
    }
}

/// Título da reunião gravada automaticamente, no horário local.
pub fn meeting_title(now: chrono::DateTime<chrono::Local>) -> String {
    format!("Teams {}", now.format("%Y-%m-%d %Hh%M"))
}

/// Nome de subchave do registro que pertence ao Teams (novo ou clássico).
/// Exemplos: "MSTeams_8wekyb3d8bbwe" (app empacotado) e
/// "C:#Users#fulano#AppData#Local#Microsoft#Teams#current#Teams.exe" (clássico).
pub fn is_teams_key(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("msteams_")
        || n.starts_with("microsoftteams_")
        || n.ends_with("#teams.exe")
        || n.ends_with("#ms-teams.exe")
}

pub fn autorecord_enabled() -> bool {
    !matches!(
        std::env::var("MEETILY_TEAMS_AUTORECORD").as_deref(),
        Ok("0") | Ok("false") | Ok("off")
    )
}

#[cfg(windows)]
mod platform {
    use super::is_teams_key;
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    const MIC_STORE: &str =
        r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";

    fn key_in_use(key: &RegKey) -> bool {
        let start: u64 = key.get_value("LastUsedTimeStart").unwrap_or(0);
        let stop: u64 = key.get_value("LastUsedTimeStop").unwrap_or(1);
        start > 0 && stop == 0
    }

    /// true se alguma instalação do Teams estiver usando o microfone agora.
    pub fn teams_mic_in_use() -> bool {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let Ok(store) = hkcu.open_subkey(MIC_STORE) else {
            return false;
        };

        // Apps empacotados (Teams novo) ficam direto na raiz.
        for name in store.enum_keys().flatten() {
            if is_teams_key(&name) {
                if let Ok(k) = store.open_subkey(&name) {
                    if key_in_use(&k) {
                        return true;
                    }
                }
            }
        }

        // Apps não empacotados (Teams clássico) ficam em NonPackaged.
        if let Ok(np) = store.open_subkey("NonPackaged") {
            for name in np.enum_keys().flatten() {
                if is_teams_key(&name) {
                    if let Ok(k) = np.open_subkey(&name) {
                        if key_in_use(&k) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
}

/// Inicia a vigilância em segundo plano. No macOS e no Linux não faz nada.
pub fn spawn<R: tauri::Runtime>(app: tauri::AppHandle<R>) {
    #[cfg(windows)]
    {
        if !autorecord_enabled() {
            log::info!("TeamsWatcher: desligado por MEETILY_TEAMS_AUTORECORD");
            return;
        }
        tauri::async_runtime::spawn(async move {
            log::info!("TeamsWatcher: iniciado");
            let mut debouncer = Debouncer::new();
            loop {
                let in_use = tauri::async_runtime::spawn_blocking(platform::teams_mic_in_use)
                    .await
                    .unwrap_or(false);
                let recording = crate::audio::recording_commands::is_recording().await;

                match debouncer.step(in_use, recording, Instant::now()) {
                    Action::Start => {
                        let title = meeting_title(chrono::Local::now());
                        log::info!("TeamsWatcher: chamada detectada, iniciando gravação '{}'", title);
                        crate::tray::start_recording_from_backend(&app, Some(title), false);
                    }
                    Action::Stop => {
                        log::info!("TeamsWatcher: chamada encerrada, parando gravação");
                        crate::tray::stop_recording_and_finalize(app.clone()).await;
                    }
                    Action::None => {}
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        });
    }

    #[cfg(not(windows))]
    {
        let _ = app;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(base: Instant, secs: u64) -> Instant {
        base + Duration::from_secs(secs)
    }

    #[test]
    fn starts_after_delay_and_stops_after_idle() {
        let b = Instant::now();
        let mut d = Debouncer::new();
        assert_eq!(d.step(true, false, t(b, 0)), Action::None);
        assert_eq!(d.step(true, false, t(b, 3)), Action::None);
        assert_eq!(d.step(true, false, t(b, 6)), Action::Start);
        // Gravando durante a chamada: nada a fazer.
        assert_eq!(d.step(true, true, t(b, 60)), Action::None);
        // Microfone fechado, ainda dentro da tolerância.
        assert_eq!(d.step(false, true, t(b, 100)), Action::None);
        assert_eq!(d.step(false, true, t(b, 120)), Action::None);
        assert_eq!(d.step(false, true, t(b, 131)), Action::Stop);
        assert!(!d.auto_started());
    }

    #[test]
    fn short_mic_test_does_not_record() {
        let b = Instant::now();
        let mut d = Debouncer::new();
        assert_eq!(d.step(true, false, t(b, 0)), Action::None);
        assert_eq!(d.step(true, false, t(b, 3)), Action::None);
        assert_eq!(d.step(false, false, t(b, 4)), Action::None);
        assert_eq!(d.step(true, false, t(b, 6)), Action::None);
    }

    #[test]
    fn brief_drop_does_not_stop() {
        let b = Instant::now();
        let mut d = Debouncer::new();
        d.step(true, false, t(b, 0));
        assert_eq!(d.step(true, false, t(b, 5)), Action::Start);
        assert_eq!(d.step(false, true, t(b, 50)), Action::None);
        assert_eq!(d.step(true, true, t(b, 60)), Action::None);
        assert_eq!(d.step(false, true, t(b, 70)), Action::None);
        assert_eq!(d.step(false, true, t(b, 95)), Action::None);
    }

    #[test]
    fn manual_recording_is_left_alone() {
        let b = Instant::now();
        let mut d = Debouncer::new();
        assert_eq!(d.step(true, true, t(b, 0)), Action::None);
        assert_eq!(d.step(true, true, t(b, 30)), Action::None);
        assert_eq!(d.step(false, true, t(b, 40)), Action::None);
        assert_eq!(d.step(false, true, t(b, 100)), Action::None);
    }

    #[test]
    fn manual_stop_mid_call_is_respected() {
        let b = Instant::now();
        let mut d = Debouncer::new();
        d.step(true, false, t(b, 0));
        assert_eq!(d.step(true, false, t(b, 5)), Action::Start);
        // Pessoa parou manualmente: não recomeça na mesma chamada.
        assert_eq!(d.step(true, false, t(b, 60)), Action::None);
        assert_eq!(d.step(false, false, t(b, 70)), Action::None);
        assert_eq!(d.step(false, false, t(b, 101)), Action::None);
        assert!(!d.auto_started());
        // Nova chamada grava de novo.
        d.step(true, false, t(b, 200));
        assert_eq!(d.step(true, false, t(b, 205)), Action::Start);
    }

    #[test]
    fn teams_key_names() {
        assert!(is_teams_key("MSTeams_8wekyb3d8bbwe"));
        assert!(is_teams_key("MicrosoftTeams_8wekyb3d8bbwe"));
        assert!(is_teams_key(r"C:#Users#ana#AppData#Local#Microsoft#Teams#current#Teams.exe"));
        assert!(!is_teams_key("Microsoft.WindowsCamera_8wekyb3d8bbwe"));
        assert!(!is_teams_key(r"C:#Program Files#meetily#meetily.exe"));
        assert!(!is_teams_key(r"C:#Program Files#Zoom#bin#Zoom.exe"));
    }

    #[test]
    fn title_format() {
        use chrono::TimeZone;
        let dt = chrono::Local.with_ymd_and_hms(2026, 11, 27, 14, 5, 0).unwrap();
        assert_eq!(meeting_title(dt), "Teams 2026-11-27 14h05");
    }
}
