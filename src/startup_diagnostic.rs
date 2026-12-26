use anyhow::Result;
use std::{error::Error, fmt};

#[derive(Clone, Copy, Debug)]
pub enum Phase {
    Configuration,
    State,
    Adapter,
    // Callers supply only fixed platform labels, never configured values.
    Connector(&'static str),
}

#[derive(Debug)]
pub struct Failure {
    phase: Phase,
    category: &'static str,
}

impl Failure {
    pub fn new(phase: Phase, category: &'static str) -> Self {
        Self { phase, category }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        let phase = match self.phase {
            Phase::Configuration => "configuration",
            Phase::State => "state",
            Phase::Adapter => "adapter",
            Phase::Connector(platform) => {
                return write!(
                    output,
                    "Chat bridge failed: phase=connector platform={platform} category={}.",
                    self.category
                );
            }
        };
        write!(
            output,
            "Chat bridge failed: phase={phase} category={}.",
            self.category
        )
    }
}

impl Error for Failure {}

pub trait ResultExt<T> {
    fn startup(self, phase: Phase, category: &'static str) -> Result<T>;
}

impl<T, E: Into<anyhow::Error>> ResultExt<T> for std::result::Result<T, E> {
    fn startup(self, phase: Phase, category: &'static str) -> Result<T> {
        // Do not attach an underlying error: URLs, paths and response bodies
        // can appear even in Debug output or nested causes. Allowlisted
        // configuration diagnostics are the exception: they are built only
        // from setting names, variable names, and file names, and naming
        // the specific problem is the point of the check.
        self.map_err(|error| {
            let error: anyhow::Error = error.into();
            if error.is::<soulsteads_messaging::config::Diagnostic>() {
                error
            } else {
                Failure::new(phase, category).into()
            }
        })
    }
}
