use serde::Deserialize;
use std::{env, error::Error, fs, path::Path, process::Command};
use transcribe_cpp::{
    Backend, Model, ModelOptions, ParakeetVocabularyOptions, RunExtension, RunOptions,
    SessionOptions,
};

const MAX_SAMPLES: usize = 10 * 60 * 16_000;

#[derive(Deserialize)]
#[serde(untagged)]
enum VocabularyEntry {
    Term(String),
    WithAliases {
        term: String,
        #[serde(default)]
        sounds_like: Vec<String>,
    },
}

fn decode_audio(path: &Path) -> Result<Vec<f32>, Box<dyn Error>> {
    // Decode at most one second beyond the limit so oversized audio is
    // rejected rather than silently cut short.
    let output = Command::new(env!("PARAKEET_FFMPEG"))
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-format_whitelist",
            "aac,flac,matroska,mov,mp3,ogg,wav",
            "-i",
        ])
        .arg(path)
        .args([
            "-map", "0:a:0", "-ac", "1", "-ar", "16000", "-t", "601", "-f", "f32le", "pipe:1",
        ])
        .output()?;
    if !output.status.success() {
        return Err("could not decode the audio recording".into());
    }
    if output.stdout.len() > MAX_SAMPLES * 4 {
        return Err("Parakeet recordings must be at most 10 minutes".into());
    }
    let (samples, tail) = output.stdout.as_chunks::<4>();
    if !tail.is_empty() {
        return Err("audio decoder returned incomplete samples".into());
    }
    if samples.is_empty() {
        return Err("empty transcript: no audio samples".into());
    }
    Ok(samples.iter().copied().map(f32::from_le_bytes).collect())
}

fn main() -> Result<(), Box<dyn Error>> {
    let [_, model, vocabulary, input, output]: [_; 5] = env::args_os()
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "usage: hermes-parakeet MODEL VOCABULARY INPUT OUTPUT")?;
    let entries: Vec<VocabularyEntry> = serde_json::from_slice(&fs::read(vocabulary)?)?;
    let mut terms = Vec::new();
    let mut aliases = Vec::new();
    for (index, entry) in entries.into_iter().enumerate() {
        match entry {
            VocabularyEntry::Term(term) => terms.push(term),
            VocabularyEntry::WithAliases { term, sounds_like } => {
                terms.push(term);
                aliases.extend(sounds_like.into_iter().map(|alias| (index, alias)));
            }
        }
    }

    let audio = decode_audio(Path::new(&input))?;
    let model = Model::load_with(
        model,
        &ModelOptions {
            backend: Backend::Cpu,
            ..ModelOptions::default()
        },
    )?;
    let result = model
        .session_with(&SessionOptions {
            n_threads: 4,
            ..SessionOptions::default()
        })?
        .run(
            &audio,
            &RunOptions {
                vocabulary: terms,
                family: Some(RunExtension::ParakeetVocabulary(
                    ParakeetVocabularyOptions {
                        // Above Hex's Normal (1.5): over 151 saved dictations
                        // it fixed three more terms and broke none.
                        boost: Some(2.5),
                        sounds_like: aliases,
                        ..ParakeetVocabularyOptions::default()
                    },
                )),
                ..RunOptions::default()
            },
        )?;
    let text = result.text.trim();
    if text.is_empty() {
        // Hermes's audio endpoint recognizes this as silence and returns "".
        return Err("empty transcript: no speech recognized".into());
    }
    fs::write(output, text)?;
    Ok(())
}
