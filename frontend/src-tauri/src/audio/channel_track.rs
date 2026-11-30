//! Energia por canal ao longo da gravacao: microfone (quem usa o PC) e som do
//! sistema (quem fala do outro lado da chamada).
//!
//! O pipeline mistura os dois canais antes de transcrever, entao o texto nao
//! sabe de onde veio a fala. Aqui guardamos, a cada quadro de 250 ms, o RMS
//! de cada canal na mesma linha do tempo do VAD (amostras ja processadas).
//! No fim da gravacao o arquivo canais.json vai para a pasta da reuniao e o
//! pos-processamento marca cada trecho como "microfone" ou "sistema".

use std::path::Path;
use std::sync::Mutex;

use anyhow::Result;

/// Duracao de cada quadro, em segundos.
pub const FRAME_SEC: f64 = 0.25;

struct Track {
    sample_rate: u32,
    samples_seen: u64,
    acc_mic: f64,
    acc_sys: f64,
    acc_n: u64,
    frames: Vec<[f32; 3]>,
}

static TRACK: Mutex<Track> = Mutex::new(Track {
    sample_rate: 48_000,
    samples_seen: 0,
    acc_mic: 0.0,
    acc_sys: 0.0,
    acc_n: 0,
    frames: Vec::new(),
});

/// Zera a trilha no inicio de uma gravacao.
pub fn reset(sample_rate: u32) {
    if let Ok(mut t) = TRACK.lock() {
        t.sample_rate = sample_rate.max(1);
        t.samples_seen = 0;
        t.acc_mic = 0.0;
        t.acc_sys = 0.0;
        t.acc_n = 0;
        t.frames.clear();
    }
}

/// Registra uma janela alinhada de microfone e sistema (antes da mistura).
pub fn push(mic: &[f32], sys: &[f32]) {
    let Ok(mut t) = TRACK.lock() else { return };
    let frame_len = (t.sample_rate as f64 * FRAME_SEC).round().max(1.0) as u64;
    let n = mic.len().max(sys.len());
    for i in 0..n {
        let m = mic.get(i).copied().unwrap_or(0.0) as f64;
        let s = sys.get(i).copied().unwrap_or(0.0) as f64;
        t.acc_mic += m * m;
        t.acc_sys += s * s;
        t.acc_n += 1;
        t.samples_seen += 1;
        if t.acc_n >= frame_len {
            let inicio = (t.samples_seen - t.acc_n) as f64 / t.sample_rate as f64;
            let rms_mic = (t.acc_mic / t.acc_n as f64).sqrt();
            let rms_sys = (t.acc_sys / t.acc_n as f64).sqrt();
            t.frames.push([inicio as f32, rms_mic as f32, rms_sys as f32]);
            t.acc_mic = 0.0;
            t.acc_sys = 0.0;
            t.acc_n = 0;
        }
    }
}

/// Grava canais.json na pasta da reuniao e esvazia a trilha.
pub fn write_to(folder: &Path) -> Result<()> {
    let frames = match TRACK.lock() {
        Ok(mut t) => std::mem::take(&mut t.frames),
        Err(_) => return Err(anyhow::anyhow!("trilha de canais indisponivel")),
    };
    if frames.is_empty() {
        return Ok(());
    }
    let json = serde_json::json!({
        "versao": 1,
        "quadro_s": FRAME_SEC,
        "colunas": ["inicio_s", "rms_microfone", "rms_sistema"],
        "quadros": frames,
    });
    let tmp = folder.join(".canais.json.tmp");
    std::fs::write(&tmp, serde_json::to_string(&json)?)?;
    std::fs::rename(&tmp, folder.join("canais.json"))?;
    log::info!("canais.json gravado com {} quadros", frames.len());
    Ok(())
}
