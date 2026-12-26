//! Single logout (SAML 2.0 profiles, 4.4): the messages, both ways.
//!
//! A `LogoutRequest` ends sessions, so it is only worth its signature: one is
//! required, from the identity provider's certificate, and it is checked
//! before anything the message says is read. Over the HTTP-Redirect binding
//! the signature is on the query string **as it was sent** — encoding it
//! again gives other bytes (`%2B` or `%2b`) and a signature that no longer
//! verifies — which is why the caller passes `raw_query()`, not `params`.
//!
//! What a logout message says is not a secret, and a valid one can be sent
//! again: it is accepted for a few minutes after it was issued, no longer.
//! Which sessions end is the application's part (`soli generate saml`).

use soli_crypto::rsa_key::RsaSigningKey;
use soli_crypto::rsa_oaep::RsaDecryptionKey;

use super::*;

const LOGOUT_USER: &str = "urn:oasis:names:tc:SAML:2.0:logout:user";
const STATUS_PARTIAL: &str = "urn:oasis:names:tc:SAML:2.0:status:PartialLogout";
const RSA_SHA256: &str = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256";
const DEFLATE: &str = "urn:oasis:names:tc:SAML:2.0:bindings:URL-Encoding:DEFLATE";

/// How long after it was issued a message is accepted, clock skew aside. It
/// travels in one redirect: it is used at once, or it is a copy.
const MAX_AGE: i64 = 300;

/// The most sessions one request may name.
const MAX_SESSION_INDEXES: usize = 100;

/// Where a message arrived, which decides where its signature is.
enum Binding {
    /// `GET`: the message is deflated in the query, which is what is signed.
    Redirect,
    /// `POST`: the message is a form field, and carries an XML signature.
    Post,
}

/// What the caller holds a logout message to.
struct ExpectedLogout {
    trust: Trust,
    binding: Binding,
    /// This service provider's single logout URL.
    slo_url: String,
    /// What an `EncryptedID` may be opened with.
    private_keys: Vec<RsaDecryptionKey>,
}

impl ExpectedLogout {
    fn from_json(obj: &Json) -> Result<Self, String> {
        Ok(Self {
            trust: Trust::from_json(obj)?,
            binding: match req_str(obj, "binding")?.as_str() {
                "redirect" => Binding::Redirect,
                "post" => Binding::Post,
                _ => return Err("binding must be redirect or post".to_string()),
            },
            slo_url: req_str(obj, "slo_url").map_err(|e| format!("expected {e}"))?,
            private_keys: encryption::decryption_keys(obj)?,
        })
    }
}

// ---------------------------------------------------------------------------
// Sending
// ---------------------------------------------------------------------------

/// The attributes and the issuer every message this side sends begins with.
fn opening(name: &str, id: &str, destination: &str, issuer: &str, more: &str) -> String {
    format!(
        "<samlp:{name} xmlns:samlp=\"{SAMLP_NS}\" xmlns:saml=\"{SAML_NS}\" ID=\"{id}\" \
         Version=\"2.0\" IssueInstant=\"{}\" Destination=\"{}\"{more}>\
         <saml:Issuer>{}</saml:Issuer>",
        instant(unix_now()),
        escape(destination),
        escape(issuer),
    )
}

/// `xml` as the URL that carries it to `destination`, signed.
fn signed_url(
    destination: &str,
    parameter: &str,
    xml: &str,
    relay_state: Option<&str>,
    key: &RsaSigningKey,
) -> Result<String, String> {
    let mut query = redirect_query(parameter, xml, relay_state)?;
    query.push_str("&SigAlg=");
    query.push_str(&urlencoding::encode(RSA_SHA256));
    let signature = STANDARD.encode(key.sign_sha256(query.as_bytes())?);
    query.push_str("&Signature=");
    query.push_str(&urlencoding::encode(&signature));
    Ok(with_query(destination, &query))
}

/// `Saml.logout_request`: ask for the subject's sessions to end.
pub(super) fn request(opts: &Json) -> Result<Json, String> {
    let destination = http_url(opts, "idp_slo_url")?;
    let issuer = req_str(opts, "sp_entity_id")?;
    let key = private_key(&req_str(opts, "private_key")?)?;
    let name_id = req_str(opts, "name_id")?;
    let relay_state = relay_state(opts)?;
    let id = new_id();

    let mut attributes = String::new();
    for (option, attribute) in [
        ("name_id_format", "Format"),
        ("name_qualifier", "NameQualifier"),
        ("sp_name_qualifier", "SPNameQualifier"),
    ] {
        if let Some(value) = opt_str(opts, option)? {
            attributes.push_str(&format!(" {attribute}=\"{}\"", escape(&value)));
        }
    }
    let sessions: String = strings(opts, &["session_index", "session_indexes"])?
        .iter()
        .map(|index| format!("<samlp:SessionIndex>{}</samlp:SessionIndex>", escape(index)))
        .collect();
    let xml = format!(
        "{}<saml:NameID{attributes}>{}</saml:NameID>{sessions}</samlp:LogoutRequest>",
        opening(
            "LogoutRequest",
            &id,
            &destination,
            &issuer,
            &format!(
                " Reason=\"{LOGOUT_USER}\" NotOnOrAfter=\"{}\"",
                instant(unix_now() + MAX_AGE)
            ),
        ),
        escape(&name_id),
    );
    let url = signed_url(
        &destination,
        "SAMLRequest",
        &xml,
        relay_state.as_deref(),
        &key,
    )?;
    Ok(json!({"id": id, "url": url, "xml": xml}))
}

/// `Saml.logout_response`: answer a request that was carried out.
pub(super) fn response(opts: &Json) -> Result<Json, String> {
    let destination = http_url(opts, "idp_slo_url")?;
    let issuer = req_str(opts, "sp_entity_id")?;
    let key = private_key(&req_str(opts, "private_key")?)?;
    let request_id = req_str(opts, "in_response_to")?;
    let id = new_id();
    let xml = format!(
        "{}<samlp:Status><samlp:StatusCode Value=\"{STATUS_SUCCESS}\"/></samlp:Status>\
         </samlp:LogoutResponse>",
        opening(
            "LogoutResponse",
            &id,
            &destination,
            &issuer,
            &format!(" InResponseTo=\"{}\"", escape(&request_id)),
        ),
    );
    // Whatever the request carried goes back, however long.
    let relay_state = opt_str(opts, "relay_state")?;
    let url = signed_url(
        &destination,
        "SAMLResponse",
        &xml,
        relay_state.as_deref(),
        &key,
    )?;
    Ok(json!({"id": id, "url": url, "xml": xml}))
}

// ---------------------------------------------------------------------------
// Receiving
// ---------------------------------------------------------------------------

/// The value of `name` in a query, as it was sent. A name given twice is
/// refused: which of the two is signed and which is read is how a message
/// gets a signature it does not own.
fn raw_parameter<'q>(query: &'q str, name: &str) -> Result<Option<&'q str>, String> {
    let mut values = query.split('&').filter_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then_some(value)
    });
    let value = values.next();
    if values.next().is_some() {
        return Err(format!("the query gives {name} more than once"));
    }
    Ok(value)
}

fn decoded(value: &str, name: &str) -> Result<String, String> {
    urlencoding::decode(&value.replace('+', " "))
        .map(|text| text.into_owned())
        // ignored: the byte at fault says nothing more
        .map_err(|_| format!("{name} is not UTF-8"))
}

/// A message whose signature has been verified, except the XML one a posted
/// message carries: `verified` checks that, over the parsed document.
struct Received {
    xml: String,
    relay_state: Option<String>,
}

/// The message in a query string, its signature verified over the bytes sent.
fn from_query(query: &str, parameter: &str, trust: &Trust) -> Result<Received, String> {
    if query.len() > MAX_RESPONSE_BYTES {
        return Err("the message is too large".to_string());
    }
    let required =
        |name: &str| raw_parameter(query, name)?.ok_or_else(|| format!("the query has no {name}"));
    if let Some(encoding) = raw_parameter(query, "SAMLEncoding")? {
        if decoded(encoding, "SAMLEncoding")? != DEFLATE {
            return Err("unsupported SAMLEncoding (only DEFLATE)".to_string());
        }
    }
    let message = required(parameter)?;
    let relay_state = raw_parameter(query, "RelayState")?;
    let (Some(algorithm), Some(signature)) = (
        raw_parameter(query, "SigAlg")?,
        raw_parameter(query, "Signature")?,
    ) else {
        return Err("the message is not signed (no SigAlg and Signature in the query)".to_string());
    };

    let mut signed = format!("{parameter}={message}");
    if let Some(relay_state) = relay_state {
        signed.push_str(&format!("&RelayState={relay_state}"));
    }
    signed.push_str(&format!("&SigAlg={algorithm}"));
    let hash = signature_hash_of(&decoded(algorithm, "SigAlg")?, trust.allow_sha1)?;
    let signature = decode_base64(&decoded(signature, "Signature")?, "the signature")?;
    signing_key(signed.as_bytes(), &signature, hash, trust, "query")?;

    let deflated = decode_base64(&decoded(message, parameter)?, "the message")?;
    let xml = super::super::deflate::inflate_up_to(&deflated, MAX_RESPONSE_BYTES as u64)?
        .ok_or("the message is too large")?;
    Ok(Received {
        xml: utf8(xml)?,
        relay_state: relay_state
            .map(|value| decoded(value, "RelayState"))
            .transpose()?,
    })
}

fn utf8(bytes: Vec<u8>) -> Result<String, String> {
    // ignored: the byte at fault says nothing more
    String::from_utf8(bytes).map_err(|_| "the message is not UTF-8".to_string())
}

/// The root of `message`, once its signature is verified and what every
/// logout message must say has been checked: the element named `name`, its
/// issuer, where it was sent and when. `ids` holds the ids it uses.
fn verified(
    message: &str,
    (parameter, name): (&str, &str),
    expected: &ExpectedLogout,
    ids: &mut BTreeSet<String>,
) -> Result<(Element, Option<String>), String> {
    let received = match expected.binding {
        Binding::Redirect => from_query(message, parameter, &expected.trust)?,
        Binding::Post => {
            if message.len() > MAX_RESPONSE_BYTES {
                return Err("the message is too large".to_string());
            }
            Received {
                xml: utf8(decode_base64(message, "the message")?)?,
                // A form field of its own, which nothing signs.
                relay_state: None,
            }
        }
    };
    let document =
        parse_document(&received.xml).map_err(|e| format!("the message is not XML: {e}"))?;
    refuse_hostile(&document, ids)?;

    let root = Scoped::root(&document);
    if !root.is(SAMLP_NS, name) {
        return Err(format!("the document is not a SAML {name}"));
    }
    if matches!(expected.binding, Binding::Post) {
        let signature =
            one_signature(&root)?.ok_or_else(|| format!("the <{name}> is not signed"))?;
        verify_signature(&root, &signature, &expected.trust)?;
    }

    if root.attr("Version") != Some("2.0") {
        return Err(format!("the <{name}> is not SAML 2.0"));
    }
    if root.attr("ID").is_none_or(str::is_empty) {
        return Err(format!("the <{name}> has no ID"));
    }
    // Some identity providers leave it out; one that is there is ours.
    if root
        .attr("Destination")
        .is_some_and(|destination| destination != expected.slo_url)
    {
        return Err(format!("the <{name}> is addressed to another destination"));
    }
    let trust = &expected.trust;
    let issuer = root.only(SAML_NS, "Issuer")?.text();
    if trust
        .idp_entity_id
        .as_ref()
        .is_some_and(|want| *want != issuer)
    {
        return Err(format!("the <{name}> comes from another identity provider"));
    }
    let issued = optional_instant(&root, "IssueInstant")?
        .ok_or_else(|| format!("the <{name}> has no IssueInstant"))?;
    if trust.now + trust.clock_skew < issued {
        return Err(format!("the <{name}> is not valid yet"));
    }
    if trust.now - trust.clock_skew >= issued + MAX_AGE {
        return Err(format!("the <{name}> has expired"));
    }
    Ok((document, received.relay_state))
}

/// `Saml.verify_logout_request`: whose sessions the identity provider ends.
pub(super) fn verify_request(message: &str, expected: &Json) -> Result<Json, String> {
    let expected = ExpectedLogout::from_json(expected)?;
    let mut ids = BTreeSet::new();
    let (document, relay_state) = verified(
        message,
        ("SAMLRequest", "LogoutRequest"),
        &expected,
        &mut ids,
    )?;
    let root = Scoped::root(&document);
    if let Some(limit) = optional_instant(&root, "NotOnOrAfter")? {
        if expected.trust.now - expected.trust.clock_skew >= limit {
            return Err("the <LogoutRequest> has expired".to_string());
        }
    }
    let opened;
    let name_id = match sealed_name_id(&root)? {
        None => root.only(SAML_NS, "NameID")?,
        Some(sealed) => {
            opened = encryption::open(&sealed, &expected.private_keys, &mut ids)?;
            Scoped::root(&opened).only(SAML_NS, "NameID")?
        }
    };
    let name = name_id.text();
    if name.is_empty() {
        return Err("the NameID is empty".to_string());
    }
    let sessions = root.named(SAMLP_NS, "SessionIndex");
    if sessions.len() > MAX_SESSION_INDEXES {
        return Err(format!(
            "the <LogoutRequest> names more than {MAX_SESSION_INDEXES} sessions"
        ));
    }
    Ok(json!({
        "id": root.attr("ID"),
        "issuer": root.only(SAML_NS, "Issuer")?.text(),
        "name_id": name,
        "name_id_format": name_id.attr("Format"),
        "name_qualifier": name_id.attr("NameQualifier"),
        "sp_name_qualifier": name_id.attr("SPNameQualifier"),
        // None: every session of that subject ends.
        "session_indexes": sessions.iter().map(Scoped::text).collect::<Vec<_>>(),
        "relay_state": relay_state,
    }))
}

/// `Saml.verify_logout_response`: whether the identity provider did as asked.
pub(super) fn verify_response(message: &str, obj: &Json) -> Result<Json, String> {
    let expected = ExpectedLogout::from_json(obj)?;
    let request_id = req_str(obj, "request_id")
        .map_err(|e| format!("expected {e} (the id Saml.logout_request returned)"))?;
    let (document, relay_state) = verified(
        message,
        ("SAMLResponse", "LogoutResponse"),
        &expected,
        &mut BTreeSet::new(),
    )?;
    let root = Scoped::root(&document);
    if root.attr("InResponseTo") != Some(request_id.as_str()) {
        return Err("the <LogoutResponse> answers another request".to_string());
    }
    // Some sessions elsewhere may have outlived the logout: said beside a
    // success, or in place of one.
    let (code, detail) = status_of(&root)?;
    let partial = detail == Some(STATUS_PARTIAL);
    if code != STATUS_SUCCESS && !partial {
        return Err(refusal(code, detail));
    }
    Ok(json!({
        "id": root.attr("ID"),
        "issuer": root.only(SAML_NS, "Issuer")?.text(),
        "in_response_to": request_id,
        "partial": partial,
        "relay_state": relay_state,
    }))
}

#[cfg(test)]
#[path = "logout_tests.rs"]
mod tests;
