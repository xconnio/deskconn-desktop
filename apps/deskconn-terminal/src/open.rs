//! What `desk open PATH` asks for, and the link that hands it to DeskConn Desktop, which has the
//! editor: `deskconn://open?machine=REALM&path=PATH`.

use anyhow::{Context, Result, bail};
use url::Url;

use crate::daemon::Machine;

/// `desk open` was run in a terminal: a file or folder on its machine is to be opened.
#[derive(Clone)]
pub struct OpenPath {
    pub machine: Machine,
    pub path: String,
}

impl OpenPath {
    /// The link to it.
    pub fn link(&self) -> String {
        let query = [("machine", &self.machine.realm), ("path", &self.path)];
        Url::parse_with_params("deskconn://open", query)
            .expect("the link is valid")
            .into()
    }

    /// What a link is to, on one of machines.
    pub fn from_link(link: &str, machines: Vec<Machine>) -> Result<Self> {
        let link = Url::parse(link)?;
        if (link.scheme(), link.host_str()) != ("deskconn", Some("open")) {
            bail!("not a link to a file or folder");
        }
        let value = |name| link.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value);
        let path = value("path").context("the link has no path")?.into_owned();
        let realm = value("machine").context("the link has no machine")?;
        let machine = machines.into_iter().find(|machine| machine.realm == realm);
        Ok(Self {
            machine: machine.context("the link's machine isn't listed")?,
            path,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_read_back() {
        let machine: Machine = serde_json::from_str(r#"{"name": "office", "authid": "me", "realm": "a-b"}"#).unwrap();
        for path in ["/home/me/main.go", "/a b/50%&machine=x#é+?.txt"] {
            let open = OpenPath {
                machine: machine.clone(),
                path: path.to_owned(),
            };
            let read = OpenPath::from_link(&open.link(), vec![machine.clone()]).unwrap();
            assert_eq!((read.machine.realm.as_str(), read.path.as_str()), ("a-b", path));
            assert!(OpenPath::from_link(&open.link(), Vec::new()).is_err());
        }
        assert!(OpenPath::from_link("deskconn://run?machine=a-b&path=/a", vec![machine]).is_err());
    }
}
