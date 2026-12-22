//! The navigation sounds of the TV.
use std::cell::OnceCell;
use tizenforge_system::{UiSound, UiSounds};

/// Plays a navigation sound. The TV plays none when the user switched off its sound feedback.
pub fn play(sound: UiSound) {
    thread_local! { static SOUNDS: OnceCell<Option<UiSounds>> = const { OnceCell::new() }; }
    SOUNDS.with(|sounds| {
        let sounds = sounds.get_or_init(|| UiSounds::new().map_err(|e| log::warn!("ssh: navigation sounds: {e}")).ok());
        if let Some(sounds) = sounds {
            sounds.play(sound);
        }
    });
}
