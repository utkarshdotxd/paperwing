// SPDX-License-Identifier: AGPL-3.0-only

//! The old systems' merge tags, rewritten into ours.
//!
//! Interspire writes `%%emailaddress%%` and `%%Field Label%%`. Ours is `{{ email }}` and
//! `{{ field_key }}`. A tag with no equivalent is left exactly as written and reported, never
//! guessed at: a wrong guess would put someone else's data, or nothing, into an email.

/// `fields` is (label, key) for every custom field that was imported.
///
/// Returns the rewritten HTML and one warning per distinct tag that could not be mapped.
pub fn translate(html: &str, fields: &[(String, String)]) -> (String, Vec<String>) {
    let mut out = String::with_capacity(html.len());
    let mut warnings: Vec<String> = vec![];
    let mut rest = html;
    while let Some(start) = rest.find("%%") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(len) = after.find("%%") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let name = &after[..len];
        // A tag is short and one line; anything else is two unrelated `%%` (a CSS percentage).
        if name.is_empty() || name.len() > 80 || name.contains(['\n', '\r', '<', '>', '"']) {
            out.push_str("%%");
            rest = after;
            continue;
        }
        match map(name, fields) {
            Mapped::Field(key) => {
                out.push_str("{{ ");
                out.push_str(&key);
                out.push_str(" }}");
            }
            Mapped::OldUnsubscribe => {
                out.push('#');
                warn(
                    &mut warnings,
                    "has the old unsubscribe link, now `#`: the footer Paperwing adds carries the real one, so remove the old link",
                );
            }
            Mapped::Unknown => {
                out.push_str("%%");
                out.push_str(name);
                out.push_str("%%");
                warn(
                    &mut warnings,
                    &format!("the tag `%%{name}%%` has no equivalent and was left as written"),
                );
            }
        }
        rest = &after[len + 2..];
    }
    out.push_str(rest);
    (out, warnings)
}

/// listmonk's Go-template tags, for the few that have an equivalent. `fields` is (name, key) for
/// each subscriber attribute that was imported.
pub fn translate_listmonk(html: &str, fields: &[(String, String)]) -> (String, Vec<String>) {
    let mut out = String::with_capacity(html.len());
    let mut warnings: Vec<String> = vec![];
    let mut rest = html;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(len) = after.find("}}") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let inner = after[..len].trim();
        let mapped = match inner {
            ".Subscriber.Email" => Some("email".to_owned()),
            ".Subscriber.FirstName" => Some("first_name".to_owned()),
            ".Subscriber.LastName" => Some("last_name".to_owned()),
            _ => inner
                .strip_prefix(".Subscriber.Attribs.")
                .and_then(|name| fields.iter().find(|(n, _)| n == name))
                .map(|(_, key)| key.clone()),
        };
        match mapped {
            Some(key) => {
                out.push_str("{{ ");
                out.push_str(&key);
                out.push_str(" }}");
            }
            None if inner == "UnsubscribeURL" || inner == "OptinURL" => {
                out.push('#');
                warn(
                    &mut warnings,
                    "has a listmonk unsubscribe or opt-in link, now `#`: the footer Paperwing adds carries the real unsubscribe link",
                );
            }
            None => {
                out.push_str("{{");
                out.push_str(&after[..len]);
                out.push_str("}}");
                warn(
                    &mut warnings,
                    &format!(
                        "the tag `{{{{ {inner} }}}}` has no equivalent and was left as written"
                    ),
                );
            }
        }
        rest = &after[len + 2..];
    }
    out.push_str(rest);
    (out, warnings)
}

enum Mapped {
    Field(String),
    OldUnsubscribe,
    Unknown,
}

fn map(name: &str, fields: &[(String, String)]) -> Mapped {
    let squashed: String = name
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_')
        .collect::<String>()
        .to_lowercase();
    match squashed.as_str() {
        "emailaddress" | "email" => return Mapped::Field("email".to_owned()),
        "firstname" => return Mapped::Field("first_name".to_owned()),
        "lastname" | "surname" => return Mapped::Field("last_name".to_owned()),
        "unsubscribelink" | "unsubscribe" => return Mapped::OldUnsubscribe,
        _ => {}
    }
    match fields
        .iter()
        .find(|(label, _)| label.trim().eq_ignore_ascii_case(name.trim()))
    {
        Some((_, key)) => Mapped::Field(key.clone()),
        None => Mapped::Unknown,
    }
}

fn warn(into: &mut Vec<String>, msg: &str) {
    if !into.iter().any(|w| w == msg) {
        into.push(msg.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields() -> Vec<(String, String)> {
        vec![("Company Name".to_owned(), "company_name".to_owned())]
    }

    #[test]
    fn maps_names_fields_and_flags_the_rest() {
        let (html, w) = translate(
            "Hi %%FirstName%% at %%Company Name%% (%%emailaddress%%) %%listname%% %%unsubscribelink%%",
            &fields(),
        );
        assert_eq!(
            html,
            "Hi {{ first_name }} at {{ company_name }} ({{ email }}) %%listname%% #"
        );
        assert_eq!(w.len(), 2);
    }

    #[test]
    fn css_percentages_are_not_tags() {
        let (html, w) = translate("<td style=\"width:50%%;\">x</td> 100%% done", &[]);
        assert!(w.is_empty());
        assert!(html.contains("50%%"));
    }

    #[test]
    fn listmonk_tags_map_and_the_rest_is_flagged() {
        let f = vec![("plan".to_owned(), "plan".to_owned())];
        let (html, w) = translate_listmonk(
            "Hi {{ .Subscriber.FirstName }} ({{ .Subscriber.Attribs.plan }}) {{ UnsubscribeURL }} {{ TrackLink \"x\" }}",
            &f,
        );
        assert!(html.starts_with("Hi {{ first_name }} ({{ plan }}) # "));
        assert_eq!(w.len(), 2);
    }

    #[test]
    fn an_unterminated_marker_survives() {
        assert_eq!(translate("a %% b", &[]).0, "a %% b");
    }
}
