//! The phone plays only itself: there is no speaker to cast to here. A [`Cast`] cannot even be
//! made, so the branches of the player for one never run, and cost nothing.

use crate::library::Track;
use std::sync::Arc;

/// A type with no values.
pub enum Never {}

pub struct Device {
    pub id: String,
    pub name: String,
    /// The browser of the remote control, on Windows.
    pub browser: bool,
}

pub enum Note {
    Finished,
    Failed(String),
    Lost { connected: bool },
}

pub struct Cast {
    pub device: Device,
    never: Never,
}

impl Cast {
    pub fn load(&self, _: Arc<Track>, _: f64) {
        match self.never {}
    }

    pub fn play(&self) {
        match self.never {}
    }

    pub fn pause(&self) {
        match self.never {}
    }

    pub fn seek(&self, _: f64) {
        match self.never {}
    }

    pub fn set_volume(&self, _: f32) {
        match self.never {}
    }

    pub fn playing(&self) -> bool {
        match self.never {}
    }

    pub fn loaded(&self) -> bool {
        match self.never {}
    }

    pub fn volume(&self) -> f32 {
        match self.never {}
    }

    pub fn position(&self) -> f64 {
        match self.never {}
    }

    pub fn update(&self) -> Vec<Note> {
        match self.never {}
    }
}
