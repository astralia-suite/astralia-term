//! OSC 8 hyperlinks. Cells written while a link is open carry `attr::LINK`
//! and the link's handle in `tile_row`/`tile_col`. Handle 0 means no link.
use std::collections::HashMap;
use std::rc::Rc;

pub const MAX_LINKS: usize = 65535;
pub const MAX_URI: usize = 2048;
pub const MAX_ID: usize = 256;

#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Hyperlink {
    pub id: Box<str>, // the `id=` parameter, "" when absent
    pub uri: Box<str>,
}

#[derive(Default)]
pub struct HyperlinkTable {
    links: Vec<Rc<Hyperlink>>,
    index: HashMap<Rc<Hyperlink>, u16>, // shares the strings with `links`
}

impl HyperlinkTable {
    pub fn clear(&mut self) {
        self.links.clear();
        self.index.clear();
    }

    /// Handle for `(id, uri)`, deduplicated; 0 when the strings are too long or
    /// the table is full (the caller then writes cells without a link).
    pub fn intern(&mut self, id: &str, uri: &str) -> u16 {
        if uri.len() > MAX_URI || id.len() > MAX_ID {
            return 0;
        }
        let link = Hyperlink {
            id: id.into(),
            uri: uri.into(),
        };
        if let Some(&h) = self.index.get(&link) {
            return h;
        }
        if self.links.len() >= MAX_LINKS {
            return 0;
        }
        let link = Rc::new(link);
        self.links.push(link.clone());
        let h = self.links.len() as u16;
        self.index.insert(link, h);
        h
    }

    pub fn len(&self) -> usize {
        self.links.len()
    }

    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    /// `None` if `handle` is 0 or not from this table.
    pub fn get(&self, handle: u16) -> Option<&Hyperlink> {
        self.links
            .get((handle as usize).checked_sub(1)?)
            .map(|l| &**l)
    }
}
