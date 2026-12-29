//! A download that ends as soon as nobody wants it any more.

use std::io::{self, Write};

use crate::update::store::Fetch;

/// Fetches as `inner` does while `wanted` says yes. The first bytes that arrive after it says no
/// end the download with an error, and no other is begun.
pub struct WhileWanted<'a> {
    pub inner: &'a dyn Fetch,
    pub wanted: &'a dyn Fn() -> bool,
}

const UNWANTED: &str = "the download was stopped";

struct Out<'a> {
    out: &'a mut dyn Write,
    wanted: &'a dyn Fn() -> bool,
}

impl Write for Out<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if !(self.wanted)() {
            return Err(io::Error::other(UNWANTED));
        }
        self.out.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl Fetch for WhileWanted<'_> {
    fn fetch(&self, url: &str, out: &mut dyn Write) -> Result<u64, String> {
        self.fetch_as(url, None, out)
    }

    fn fetch_as(
        &self,
        url: &str,
        user_agent: Option<&str>,
        out: &mut dyn Write,
    ) -> Result<u64, String> {
        if !(self.wanted)() {
            return Err(UNWANTED.into());
        }
        let wanted = self.wanted;
        self.inner
            .fetch_as(url, user_agent, &mut Out { out, wanted })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn fr17_a_download_ends_once_it_is_not_wanted() {
        struct Endless(Cell<u32>);
        impl Fetch for Endless {
            fn fetch(&self, _url: &str, out: &mut dyn Write) -> Result<u64, String> {
                loop {
                    self.0.set(self.0.get() + 1);
                    out.write_all(b"more").map_err(|e| e.to_string())?;
                }
            }
        }
        let endless = Endless(Cell::new(0));
        let wanted = || endless.0.get() < 5;
        let fetch = WhileWanted {
            inner: &endless,
            wanted: &wanted,
        };
        let mut got = Vec::new();
        assert!(fetch.fetch("x", &mut got).unwrap_err().contains("stopped"));
        assert_eq!(got.len(), 4 * 4);
        assert!(fetch.fetch("y", &mut got).is_err());
        assert_eq!(endless.0.get(), 5, "nothing else is begun");
    }
}
