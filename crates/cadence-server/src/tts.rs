//! Spoken messages. Windows uses the built-in speech synthesizer (SAPI), which is
//! offline; other systems have no synthesizer in this build and report that.

use cadence_core::{Error, Result};

/// Synthesize `text` to a WAV file. `voice` is a language tag such as `de-DE`; the
/// first installed voice of that language is used, the default voice otherwise.
pub fn synthesize(text: &str, voice: &str) -> Result<Vec<u8>> {
    let text: String = text.chars().take(500).collect();
    if text.trim().is_empty() {
        return Err(Error::InvalidInput("nothing to say".into()));
    }
    synthesize_inner(&text, voice)
}

#[cfg(not(windows))]
fn synthesize_inner(_text: &str, _voice: &str) -> Result<Vec<u8>> {
    Err(Error::Service(
        "spoken messages use the Windows speech synthesizer; build and run the Windows \
         version of Cadence to use them"
            .into(),
    ))
}

#[cfg(windows)]
fn synthesize_inner(text: &str, voice: &str) -> Result<Vec<u8>> {
    use windows::core::HSTRING;
    use windows::Media::SpeechSynthesis::{SpeechSynthesizer, VoiceInformation};
    use windows::Storage::Streams::DataReader;

    let synthesizer = SpeechSynthesizer::new()
        .map_err(|error| Error::Service(format!("speech synthesizer: {error}")))?;
    if !voice.is_empty() {
        if let Some(found) = voice_for(voice)? {
            synthesizer
                .SetVoice(&found)
                .map_err(|error| Error::Service(format!("voice {voice}: {error}")))?;
        }
    }
    let stream = synthesizer
        .SynthesizeTextToStreamAsync(&HSTRING::from(text))
        .map_err(|error| Error::Service(format!("speech synthesis: {error}")))?
        .get()
        .map_err(|error| Error::Service(format!("speech synthesis: {error}")))?;
    let size = stream
        .Size()
        .map_err(|error| Error::Service(format!("speech stream: {error}")))?;
    let reader = DataReader::CreateDataReader(&stream)
        .map_err(|error| Error::Service(format!("speech stream: {error}")))?;
    reader
        .LoadAsync(size as u32)
        .map_err(|error| Error::Service(format!("speech stream: {error}")))?
        .get()
        .map_err(|error| Error::Service(format!("speech stream: {error}")))?;
    let mut bytes = vec![0u8; size as usize];
    reader
        .ReadBytes(&mut bytes)
        .map_err(|error| Error::Service(format!("speech stream: {error}")))?;
    Ok(bytes)
}

/// The installed voices as `(display name, language)`.
#[cfg(windows)]
pub fn voices() -> Result<Vec<(String, String)>> {
    use windows::Media::SpeechSynthesis::SpeechSynthesizer;
    let all = SpeechSynthesizer::AllVoices()
        .map_err(|error| Error::Service(format!("speech voices: {error}")))?;
    let mut list = Vec::new();
    for voice in all {
        let name = voice
            .DisplayName()
            .map_err(|error| Error::Service(format!("speech voice: {error}")))?
            .to_string();
        let language = voice
            .Language()
            .map_err(|error| Error::Service(format!("speech voice: {error}")))?
            .to_string();
        list.push((name, language));
    }
    list.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    Ok(list)
}

#[cfg(windows)]
fn voice_for(language: &str) -> Result<Option<VoiceInformation>> {
    use windows::Media::SpeechSynthesis::SpeechSynthesizer;
    let all = SpeechSynthesizer::AllVoices()
        .map_err(|error| Error::Service(format!("speech voices: {error}")))?;
    for voice in all {
        let tag = voice
            .Language()
            .map_err(|error| Error::Service(format!("speech voice: {error}")))?;
        if tag.eq_ignore_ascii_case(language) || tag.starts_with(&format!("{}-", language)) {
            return Ok(Some(voice));
        }
    }
    Ok(None)
}

#[cfg(not(windows))]
pub fn voices() -> Result<Vec<(String, String)>> {
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_is_rejected() {
        assert!(synthesize("   ", "").is_err());
    }
}
