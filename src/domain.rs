//! libvirt domain XML model and `virsh` helpers.
//!
//! Parses `<domain>` XML (libvirt domain format) into a structured
//! model: identity, resources, OS, features, and devices. Includes a
//! small dependency-free XML parser sufficient for domain XML.

use std::collections::BTreeMap;

// ---------------- minimal XML ----------------

/// An XML element node.
#[derive(Debug, Clone, PartialEq)]
pub struct XmlNode {
    /// Local name (prefix stripped, e.g. "domain" from "domain xmlns=..").
    pub name: String,
    pub attrs: BTreeMap<String, String>,
    /// Direct text content (concatenated, trimmed).
    pub text: String,
    pub children: Vec<XmlNode>,
}

impl XmlNode {
    pub fn child(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.name == name)
    }

    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlNode> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// Text of first matching child.
    pub fn child_text(&self, name: &str) -> Option<String> {
        self.child(name)
            .map(|c| c.text.clone())
            .filter(|t| !t.is_empty())
    }

    /// Attr value.
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.get(name).map(|s| s.as_str())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum XmlError {
    /// Malformed markup at byte offset.
    Malformed { offset: usize, msg: String },
    /// Unclosed tag.
    Unclosed { tag: String },
}

/// Parse an XML document fragment into a forest of nodes.
/// Handles: elements, attributes (single/double quotes), text,
/// self-closing tags, comments `<!-- -->`, CDATA `<![CDATA[..]]>`,
/// processing instructions `<?..?>`, doctype-ish `<!..>` skips.
pub fn parse_xml(text: &str) -> Result<Vec<XmlNode>, XmlError> {
    let b = text.as_bytes();
    let mut pos = 0usize;
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut roots: Vec<XmlNode> = Vec::new();

    while pos < b.len() {
        if b[pos] == b'<' {
            if pos + 1 >= b.len() {
                return Err(XmlError::Malformed {
                    offset: pos,
                    msg: "trailing <".into(),
                });
            }
            match b[pos + 1] {
                b'?' => {
                    // PI: skip to ?>
                    let end = find_seq(b, pos + 2, b"?>").ok_or(XmlError::Malformed {
                        offset: pos,
                        msg: "unterminated PI".into(),
                    })?;
                    pos = end + 2;
                }
                b'!' => {
                    if b[pos..].starts_with(b"<!--") {
                        let end = find_seq(b, pos + 4, b"-->").ok_or(XmlError::Malformed {
                            offset: pos,
                            msg: "unterminated comment".into(),
                        })?;
                        pos = end + 3;
                    } else if b[pos..].starts_with(b"<![CDATA[") {
                        let end = find_seq(b, pos + 9, b"]]>").ok_or(XmlError::Malformed {
                            offset: pos,
                            msg: "unterminated CDATA".into(),
                        })?;
                        let data = &text[pos + 9..end];
                        append_text(&mut stack, data);
                        pos = end + 3;
                    } else {
                        // doctype or other declaration: skip to '>'
                        let end = b[pos..]
                            .iter()
                            .position(|&c| c == b'>')
                            .map(|i| pos + i)
                            .ok_or(XmlError::Malformed {
                                offset: pos,
                                msg: "unterminated decl".into(),
                            })?;
                        pos = end + 1;
                    }
                }
                b'/' => {
                    // close tag
                    let end = b[pos..]
                        .iter()
                        .position(|&c| c == b'>')
                        .map(|i| pos + i)
                        .ok_or(XmlError::Malformed {
                            offset: pos,
                            msg: "unterminated close".into(),
                        })?;
                    let inner = text[pos + 2..end].trim();
                    let name = inner.split_whitespace().next().unwrap_or("");
                    let Some(node) = stack.pop() else {
                        return Err(XmlError::Malformed {
                            offset: pos,
                            msg: format!("close without open: {name}"),
                        });
                    };
                    if node.name != local_name(name) {
                        return Err(XmlError::Malformed {
                            offset: pos,
                            msg: format!("mismatched </{name}> for <{}>", node.name),
                        });
                    }
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        roots.push(node);
                    }
                    pos = end + 1;
                }
                _ => {
                    // open tag
                    let gt = find_tag_end(b, pos + 1).ok_or(XmlError::Malformed {
                        offset: pos,
                        msg: "unterminated tag".into(),
                    })?;
                    let inner = &text[pos + 1..gt];
                    let (name, attrs, self_close) = parse_tag(inner)?;
                    let node = XmlNode {
                        name,
                        attrs,
                        text: String::new(),
                        children: vec![],
                    };
                    if self_close {
                        if let Some(parent) = stack.last_mut() {
                            parent.children.push(node);
                        } else {
                            roots.push(node);
                        }
                    } else {
                        stack.push(node);
                    }
                    pos = gt + 1;
                }
            }
        } else {
            // text until next '<'
            let end = b[pos..]
                .iter()
                .position(|&c| c == b'<')
                .map(|i| pos + i)
                .unwrap_or(b.len());
            let data = &text[pos..end];
            append_text(&mut stack, data);
            pos = end;
        }
    }
    if let Some(node) = stack.pop() {
        return Err(XmlError::Unclosed { tag: node.name });
    }
    Ok(roots)
}

fn find_seq(b: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    b[from..]
        .windows(pat.len())
        .position(|w| w == pat)
        .map(|i| from + i)
}

/// Find '>' not inside quotes.
fn find_tag_end(b: &[u8], from: usize) -> Option<usize> {
    let mut quote = 0u8;
    for (i, &c) in b.iter().enumerate().skip(from) {
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b'>' {
            return Some(i);
        }
    }
    None
}

fn local_name(tag: &str) -> String {
    tag.rsplit(':').next().unwrap_or(tag).to_string()
}

fn parse_attrs(s: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        // skip ws
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        // name until = or ws
        let start = i;
        while i < b.len() && b[i] != b'=' && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        let name = s[start..i].to_string();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let vstart = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                m.insert(name, s[vstart..i].to_string());
                i += 1; // skip quote
            } else {
                let vstart = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                m.insert(name, s[vstart..i].to_string());
            }
        } else {
            m.insert(name, String::new());
        }
    }
    m
}

fn parse_tag(inner: &str) -> Result<(String, BTreeMap<String, String>, bool), XmlError> {
    let inner = inner.trim();
    let self_close = inner.ends_with('/');
    let inner = inner.trim_end_matches('/').trim_end();
    // split name from attrs at first whitespace
    let mut it = inner.splitn(2, char::is_whitespace);
    let name = local_name(it.next().unwrap_or(""));
    let attrs = parse_attrs(it.next().unwrap_or(""));
    if name.is_empty() {
        return Err(XmlError::Malformed {
            offset: 0,
            msg: "empty tag".into(),
        });
    }
    Ok((name, attrs, self_close))
}

fn append_text(stack: &mut [XmlNode], data: &str) {
    if let Some(top) = stack.last_mut() {
        // preserve mixed content order loosely: append text then children
        // ordering is lost for mixed content — acceptable for domain XML
        if !top.text.is_empty() && !data.trim().is_empty() {
            top.text.push(' ');
        }
        top.text.push_str(data);
    }
}

// ---------------- domain model ----------------

/// A libvirt domain parsed from XML.
#[derive(Debug, Clone, PartialEq)]
pub struct Domain {
    pub name: String,
    pub uuid: Option<String>,
    /// Memory in KiB (max).
    pub memory_kib: u64,
    /// Current memory in KiB.
    pub current_memory_kib: Option<u64>,
    pub vcpus: u32,
    /// OS type (e.g. "hvm", "xen").
    pub os_type: Option<String>,
    /// Architecture (e.g. "x86_64").
    pub arch: Option<String>,
    /// Machine type.
    pub machine: Option<String>,
    /// Boot order/devices.
    pub boot_order: Vec<String>,
    /// Whether domain is active (from `virsh list` state, not XML).
    pub features: Vec<String>,
    pub devices: Vec<Device>,
    /// Raw XML preserved.
    pub raw: String,
}

/// A device element summarized.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    /// Device type tag: disk, interface, graphics, console, etc.
    pub kind: String,
    /// Device address if present (domain/type/bus/slot/function).
    pub address: Option<String>,
    /// Source spec (file path, dev, network name, etc.).
    pub source: Option<String>,
    /// Extra notable attrs (driver name, target dev, mac).
    pub details: BTreeMap<String, String>,
}

fn parse_devices(domain_node: &XmlNode) -> Vec<Device> {
    let mut out = Vec::new();
    if let Some(devs) = domain_node.child("devices") {
        for d in &devs.children {
            let mut dev = Device {
                kind: d.name.clone(),
                address: None,
                source: None,
                details: BTreeMap::new(),
            };
            if let Some(addr) = d.child("address") {
                let parts: Vec<String> = ["type", "domain", "bus", "slot", "function"]
                    .iter()
                    .filter_map(|k| addr.attr(k).map(|v| format!("{k}={v}")))
                    .collect();
                dev.address = Some(parts.join(","));
            }
            if let Some(src) = d.child("source") {
                // file=, dev=, network=, bridge=, mode attrs or text
                dev.source = src
                    .attr("file")
                    .or_else(|| src.attr("dev"))
                    .or_else(|| src.attr("network"))
                    .or_else(|| src.attr("bridge"))
                    .or_else(|| src.attr("name"))
                    .map(String::from)
                    .or_else(|| {
                        let t = src.text.trim();
                        if t.is_empty() {
                            None
                        } else {
                            Some(t.to_string())
                        }
                    });
            }
            // collect a few common details
            for (child, key) in [
                ("target", "target"),
                ("driver", "driver"),
                ("mac", "mac"),
                ("model", "model"),
            ] {
                if let Some(c) = d.child(child) {
                    let v = c
                        .attr("dev")
                        .or_else(|| c.attr("name"))
                        .or_else(|| c.attr("type"))
                        .or_else(|| c.attr("address"))
                        .map(String::from)
                        .or_else(|| {
                            let t = c.text.trim();
                            if t.is_empty() {
                                None
                            } else {
                                Some(t.to_string())
                            }
                        });
                    if let Some(v) = v {
                        dev.details.insert(key.to_string(), v);
                    }
                }
            }
            out.push(dev);
        }
    }
    out
}

/// Parse a libvirt domain XML document.
pub fn parse_domain(xml: &str) -> Result<Domain, DomainError> {
    let nodes = parse_xml(xml).map_err(|e| DomainError::Xml(format!("{e:?}")))?;
    let domain = nodes
        .iter()
        .find(|n| n.name == "domain")
        .ok_or(DomainError::NoDomain)?;

    let os = domain.child("os");
    let os_type = os.and_then(|o| o.child("type")).map(|t| {
        // <type arch="x86_64" machine="pc">hvm</type>
        (
            t.text.trim().to_string(),
            t.attr("arch").map(String::from),
            t.attr("machine").map(String::from),
        )
    });

    let boot = domain
        .child("os")
        .and_then(|o| o.child("boot"))
        .map(|_| ())
        .and_then(|_| domain.child("os").and_then(|o| o.child("bootdev")));
    let _ = boot;

    // boot order: <boot dev="hd"/> or <boot order="1"/> inside os
    let mut boot_order = Vec::new();
    if let Some(o) = os {
        for b in o.children_named("boot") {
            if let Some(d) = b.attr("dev") {
                boot_order.push(d.to_string());
            }
        }
        for bd in o.children_named("bootdev") {
            if let Some(d) = bd.attr("dev") {
                boot_order.push(d.to_string());
            }
        }
    }

    let features = domain
        .child("features")
        .map(|f| f.children.iter().map(|c| c.name.clone()).collect())
        .unwrap_or_default();

    Ok(Domain {
        name: domain.child_text("name").unwrap_or_default(),
        uuid: domain.child_text("uuid"),
        memory_kib: domain
            .child("memory")
            .and_then(|m| m.text.trim().parse().ok())
            .unwrap_or(0),
        current_memory_kib: domain
            .child("currentMemory")
            .and_then(|m| m.text.trim().parse().ok()),
        vcpus: domain
            .child("vcpu")
            .and_then(|v| v.text.trim().parse().ok())
            .unwrap_or(0),
        os_type: os_type.as_ref().map(|(t, _, _)| t.clone()),
        arch: os_type.as_ref().and_then(|(_, a, _)| a.clone()),
        machine: os_type.as_ref().and_then(|(_, _, m)| m.clone()),
        boot_order,
        features,
        devices: parse_devices(domain),
        raw: xml.to_string(),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum DomainError {
    Xml(String),
    NoDomain,
}

/// `virsh list` output parser: ` Id Name State` table.
#[derive(Debug, Clone, PartialEq)]
pub struct ListEntry {
    pub id: Option<u32>,
    pub name: String,
    pub state: String,
}

pub fn parse_virsh_list(text: &str) -> Vec<ListEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty()
            || t.chars().all(|c| c == '-' || c == ' ')
            || t.starts_with("Id")
            || t.starts_with("id")
        {
            continue;
        }
        let parts: Vec<&str> = t.split_whitespace().collect();
        if parts.len() >= 3 {
            out.push(ListEntry {
                id: parts[0].parse().ok(),
                name: parts[1].to_string(),
                state: parts[2..].join(" "),
            });
        } else if parts.len() == 2 {
            // `virsh list --name` gives just names
            out.push(ListEntry {
                id: None,
                name: parts[0].to_string(),
                state: parts[1].to_string(),
            });
        }
    }
    out
}

/// `virsh dominfo` key: value parser.
pub fn parse_dominfo(text: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        if let Some(c) = line.find(':') {
            let k = line[..c].trim().to_string();
            let v = line[c + 1..].trim().to_string();
            if !k.is_empty() {
                m.insert(k, v);
            }
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOMAIN: &str = r#"<?xml version="1.0"?>
<domain type="kvm">
  <name>webserver</name>
  <uuid>4a1b2c3d-1234-5678-9abc-def012345678</uuid>
  <memory unit="KiB">1048576</memory>
  <currentMemory unit="KiB">524288</currentMemory>
  <vcpu placement="static">2</vcpu>
  <os>
    <type arch="x86_64" machine="pc-q35-6.2">hvm</type>
    <boot dev="hd"/>
    <boot dev="cdrom"/>
  </os>
  <features>
    <acpi/>
    <apic/>
  </features>
  <devices>
    <disk type="file" device="disk">
      <driver name="qemu" type="qcow2"/>
      <source file="/var/lib/libvirt/images/web.qcow2"/>
      <target dev="vda" bus="virtio"/>
      <address type="pci" domain="0" bus="0" slot="4" function="0"/>
    </disk>
    <interface type="network">
      <source network="default"/>
      <mac address="52:54:00:12:34:56"/>
      <model type="virtio"/>
    </interface>
    <graphics type="spice" port="5900"/>
  </devices>
</domain>"#;

    #[test]
    fn parses_domain_xml() {
        let d = parse_domain(DOMAIN).unwrap();
        assert_eq!(d.name, "webserver");
        assert_eq!(
            d.uuid.as_deref(),
            Some("4a1b2c3d-1234-5678-9abc-def012345678")
        );
        assert_eq!(d.memory_kib, 1048576);
        assert_eq!(d.current_memory_kib, Some(524288));
        assert_eq!(d.vcpus, 2);
        assert_eq!(d.os_type.as_deref(), Some("hvm"));
        assert_eq!(d.arch.as_deref(), Some("x86_64"));
        assert_eq!(d.machine.as_deref(), Some("pc-q35-6.2"));
        assert_eq!(d.boot_order, vec!["hd".to_string(), "cdrom".to_string()]);
        assert!(d.features.contains(&"acpi".to_string()));
        assert_eq!(d.devices.len(), 3);
        let disk = &d.devices[0];
        assert_eq!(disk.kind, "disk");
        assert_eq!(
            disk.source.as_deref(),
            Some("/var/lib/libvirt/images/web.qcow2")
        );
        assert_eq!(disk.details.get("target").map(|s| s.as_str()), Some("vda"));
        assert!(disk.address.as_deref().unwrap().contains("slot=4"));
        let nic = &d.devices[1];
        assert_eq!(nic.source.as_deref(), Some("default"));
        assert_eq!(
            nic.details.get("mac").map(|s| s.as_str()),
            Some("52:54:00:12:34:56")
        );
    }

    #[test]
    fn xml_parser_basics() {
        let nodes = parse_xml("<a x=\"1\"><b>text</b><c/></a>").unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].name, "a");
        assert_eq!(nodes[0].attr("x"), Some("1"));
        assert_eq!(nodes[0].child("b").unwrap().text, "text");
        assert!(nodes[0].child("c").is_some());
    }

    #[test]
    fn xml_errors() {
        assert!(parse_xml("<a><b></a>").is_err());
        assert!(parse_xml("<a>").is_err());
    }

    #[test]
    fn parses_virsh_list() {
        let out = " Id   Name        State\n---------------------------\n 1    webserver   running\n 2    db          shut off\n -    broken     crashed\n";
        let l = parse_virsh_list(out);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].name, "webserver");
        assert_eq!(l[0].id, Some(1));
        assert_eq!(l[0].state, "running");
        assert_eq!(l[2].id, None);
    }

    #[test]
    fn parses_dominfo() {
        let text = "Id:             1\nName:           webserver\nUUID:           abc\nState:          running\nMax memory:     1048576 KiB\n";
        let m = parse_dominfo(text);
        assert_eq!(m["Name"], "webserver");
        assert_eq!(m["Max memory"], "1048576 KiB");
    }
}
