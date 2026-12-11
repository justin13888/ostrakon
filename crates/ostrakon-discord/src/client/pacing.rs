//! Request spacing policy.

use std::time::Duration;

use super::Class;

/// Minimum spacing between consecutive requests, by class, plus jitter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pacing {
    /// Between API reads.
    pub read: Duration,
    /// Between API writes (deletes).
    pub write: Duration,
    /// Between search requests.
    pub search: Duration,
    /// Between CDN downloads.
    pub cdn: Duration,
    /// Maximum random extra delay added to each request.
    pub jitter: Duration,
}

impl Pacing {
    /// The floor: production pacing can only be made slower than this.
    pub const CONSERVATIVE: Self = Self {
        read: Duration::from_millis(1000),
        write: Duration::from_millis(1500),
        search: Duration::from_millis(5000),
        cdn: Duration::from_millis(250),
        jitter: Duration::from_millis(500),
    };

    /// No spacing at all. Only for tests against a local fake server.
    pub const fn unpaced_for_tests() -> Self {
        Self {
            read: Duration::ZERO,
            write: Duration::ZERO,
            search: Duration::ZERO,
            cdn: Duration::ZERO,
            jitter: Duration::ZERO,
        }
    }

    /// Raise every value to at least [`Pacing::CONSERVATIVE`].
    pub fn at_least_conservative(self) -> Self {
        let c = Self::CONSERVATIVE;
        Self {
            read: self.read.max(c.read),
            write: self.write.max(c.write),
            search: self.search.max(c.search),
            cdn: self.cdn.max(c.cdn),
            jitter: self.jitter.max(c.jitter),
        }
    }

    pub(crate) fn spacing(&self, class: Class) -> Duration {
        match class {
            Class::Read => self.read,
            Class::Write => self.write,
            Class::Search => self.search,
            Class::Cdn => self.cdn,
        }
    }

    pub(crate) fn jitter(&self) -> Duration {
        let max = u64::try_from(self.jitter.as_millis()).unwrap_or(u64::MAX);
        if max == 0 {
            return Duration::ZERO;
        }
        Duration::from_millis(rand::random::<u64>() % (max + 1))
    }
}
