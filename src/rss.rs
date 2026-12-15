//! Generic RSS/Atom feed parser (shared by news providers).

use quick_xml::Reader;
use quick_xml::events::Event;

#[derive(Debug, Clone, Default)]
pub struct FeedItem {
    pub title: String,
    pub link: String,
    pub description: String,
    pub pub_date: String,
}

/// Parse an RSS 2.0, RDF/RSS 1.0 or Atom feed into a list of items.
#[allow(clippy::collapsible_if, clippy::collapsible_match)]
pub fn parse_items(payload: &str) -> Vec<FeedItem> {
    let mut reader = Reader::from_str(payload);
    reader.config_mut().trim_text(true);
    let mut items = Vec::new();
    let mut current: Option<FeedItem> = None;
    let mut in_item = false;
    let mut in_entry = false;
    let mut tag = String::new();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let lname = name.to_ascii_lowercase();
                if lname == "item" {
                    in_item = true;
                    current = Some(FeedItem::default());
                } else if lname == "entry" {
                    in_entry = true;
                    current = Some(FeedItem::default());
                } else if in_item || in_entry {
                    tag = lname;
                }
            }
            Ok(Event::Empty(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if (in_item || in_entry)
                    && (name == "link" || name == "media:content" || name == "media:thumbnail")
                {
                    // Atom link href
                    for attr in e.attributes().flatten() {
                        let key = String::from_utf8_lossy(attr.key.as_ref()).to_ascii_lowercase();
                        if key == "href" {
                            let val = String::from_utf8_lossy(&attr.value).to_string();
                            if let Some(item) = current.as_mut() {
                                if item.link.is_empty() {
                                    item.link = val;
                                }
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(t)) => {
                if (in_item || in_entry) && !tag.is_empty() {
                    let text = t.unescape().map(|s| s.to_string()).unwrap_or_default();
                    if let Some(item) = current.as_mut() {
                        match tag.as_str() {
                            "title" => {
                                if item.title.is_empty() {
                                    item.title = text;
                                } else {
                                    item.title.push(' ');
                                    item.title.push_str(&text);
                                }
                            }
                            "link" => {
                                if item.link.is_empty() {
                                    item.link = text;
                                }
                            }
                            "description" | "summary" | "content" | "content:encoded" => {
                                if item.description.is_empty() {
                                    item.description = text;
                                } else {
                                    item.description.push(' ');
                                    item.description.push_str(&text);
                                }
                            }
                            "pubdate" | "published" | "updated" | "dc:date" | "date" => {
                                if item.pub_date.is_empty() {
                                    item.pub_date = text;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::CData(t)) => {
                if (in_item || in_entry) && !tag.is_empty() {
                    let text = String::from_utf8_lossy(t.as_ref()).to_string();
                    if let Some(item) = current.as_mut() {
                        match tag.as_str() {
                            "description" | "summary" | "content" | "content:encoded" => {
                                if item.description.is_empty() {
                                    item.description = text;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if name == "item" || name == "entry" {
                    if let Some(item) = current.take() {
                        if !item.title.is_empty() || !item.link.is_empty() {
                            items.push(item);
                        }
                    }
                    in_item = false;
                    in_entry = false;
                } else if in_item || in_entry {
                    tag.clear();
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    items
}
