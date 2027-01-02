use crate::config::ConfigError;

const CURRENT: &str = "OUTREACH_LINK_KEY";
const ID: &str = "OUTREACH_LINK_KEY_ID";
const PREVIOUS: &str = "OUTREACH_LINK_KEYS_PREVIOUS";

#[test]
fn outreach_key_configuration_rejects_incomplete_sets_and_duplicate_ids() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let good = STANDARD.encode([3; 32]);
    let short = STANDARD.encode([3; 31]);
    let parse = |id: &str, current: &str, previous: &str| {
        LinkKeys::from_lookup(&|name| match name {
            ID => Some(id.into()),
            CURRENT => Some(current.into()),
            PREVIOUS => Some(previous.into()),
            _ => None,
        })
    };
    assert!(parse("", "", "").unwrap().is_none());
    assert_eq!(
        parse("k1", "", "").unwrap_err(),
        ConfigError::Missing { name: CURRENT }
    );
    assert_eq!(
        parse("", &good, "").unwrap_err(),
        ConfigError::Missing { name: ID }
    );
    assert_eq!(
        parse("k1", &short, "").unwrap_err(),
        ConfigError::Invalid { name: CURRENT }
    );
    for invalid in [
        "malformed".to_string(),
        format!("k1:{good}"),
        format!("k2:{short}"),
        format!("k2:{good},k2:{good}"),
        format!("k2:{good},k3:{good},k4:{good},k5:{good}"),
    ] {
        assert_eq!(
            parse("k1", &good, &invalid).unwrap_err(),
            ConfigError::Invalid { name: PREVIOUS }
        );
    }
    let keys = parse("k1", &good, &format!("k2:{good}")).unwrap().unwrap();
    assert_eq!(keys.current.id, "k1");
    assert_eq!(keys.previous.len(), 1);
    assert!(!format!("{keys:?}").contains(&good));
}

use crate::config::lookup_var;
use crate::secret::Secret;
use base64::{Engine as _, engine::general_purpose::STANDARD};

#[derive(Debug, Clone)]
pub struct LinkKey {
    pub id: String,
    pub bytes: Secret<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct LinkKeys {
    pub current: LinkKey,
    pub previous: Vec<LinkKey>,
}

fn parse(id: &str, value: &str, name: &'static str) -> Result<LinkKey, ConfigError> {
    let bytes = STANDARD
        .decode(value)
        .map_err(|_| ConfigError::Invalid { name })?;
    if bytes.len() < 32
        || id.is_empty()
        || id.contains([',', ':'])
        || id.chars().any(char::is_whitespace)
    {
        return Err(ConfigError::Invalid { name });
    }
    Ok(LinkKey {
        id: id.to_owned(),
        bytes: Secret::new(bytes),
    })
}

impl LinkKeys {
    pub fn from_lookup(
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, ConfigError> {
        let id = lookup_var(lookup, ID);
        let value = lookup_var(lookup, CURRENT);
        let retained = lookup_var(lookup, PREVIOUS);
        if id.is_none() && value.is_none() && retained.is_none() {
            return Ok(None);
        }
        let id = id.ok_or(ConfigError::Missing { name: ID })?;
        let value = value.ok_or(ConfigError::Missing { name: CURRENT })?;
        let current = parse(&id, &value, CURRENT)?;
        let mut previous: Vec<LinkKey> = Vec::new();
        if let Some(retained) = retained {
            for entry in retained.split(',') {
                let invalid = ConfigError::Invalid { name: PREVIOUS };
                let (id, value) = entry.split_once(':').ok_or_else(|| invalid.clone())?;
                if previous.len() == 3
                    || id == current.id
                    || previous.iter().any(|key| key.id == id)
                {
                    return Err(invalid);
                }
                previous.push(parse(id, value, PREVIOUS)?);
            }
        }
        Ok(Some(Self { current, previous }))
    }
}
