//! Single logout: what is sent, and what a message that ends sessions is
//! held to before it does.

use super::super::tests::*;
use super::*;

type Done = Result<(), Box<dyn std::error::Error>>;

const OTHER_KEY: &str = include_str!("../../../../tests/fixtures/saml/other.key");
const SLO: &str = "https://app.test/saml/slo";
const IDP_SLO: &str = "https://idp.test/slo";

const REQUEST: (&str, &str) = ("SAMLRequest", "LogoutRequest");
const RESPONSE: (&str, &str) = ("SAMLResponse", "LogoutResponse");

/// What this service provider holds the identity provider's messages to.
fn held(binding: &str, more: Json) -> Json {
    let mut opts = json!({
        "certificate": IDP_CERT, "idp_entity_id": IDP, "slo_url": SLO,
        "binding": binding, "now": NOW + 10, "request_id": "_req1",
    });
    for (key, value) in more.as_object().into_iter().flatten() {
        opts[key] = value.clone();
    }
    opts
}

fn request_xml() -> String {
    format!(
        "<samlp:LogoutRequest xmlns:samlp=\"{SAMLP_NS}\" xmlns:saml=\"{SAML_NS}\" ID=\"_l1\" \
         Version=\"2.0\" IssueInstant=\"{}\" Destination=\"{SLO}\" NotOnOrAfter=\"{}\">\
         <saml:Issuer>{IDP}</saml:Issuer>\
         <saml:NameID Format=\"urn:f\" NameQualifier=\"q\" SPNameQualifier=\"s\">ada</saml:NameID>\
         <samlp:SessionIndex>_s1</samlp:SessionIndex><samlp:SessionIndex>_s2</samlp:SessionIndex>\
         </samlp:LogoutRequest>",
        instant(NOW),
        instant(NOW + 200),
    )
}

fn response_xml() -> String {
    format!(
        "<samlp:LogoutResponse xmlns:samlp=\"{SAMLP_NS}\" xmlns:saml=\"{SAML_NS}\" ID=\"_l1\" \
         Version=\"2.0\" IssueInstant=\"{}\" Destination=\"{SLO}\" InResponseTo=\"_req1\">\
         <saml:Issuer>{IDP}</saml:Issuer><samlp:Status>\
         <samlp:StatusCode Value=\"{STATUS_SUCCESS}\"/></samlp:Status></samlp:LogoutResponse>",
        instant(NOW),
    )
}

/// `xml` as the query an identity provider sends, signed with `key`.
fn query_with(
    parameter: &str,
    xml: &str,
    relay: Option<&str>,
    key: &str,
) -> Result<String, String> {
    let url = signed_url(
        "https://app.test/",
        parameter,
        xml,
        relay,
        &private_key(key)?,
    )?;
    Ok(url["https://app.test/?".len()..].to_string())
}

/// `xml` as the form field an identity provider posts, signed on its root.
fn post_with(xml: &str, key: &str) -> Result<String, String> {
    let signature = signature_for(xml, "_l1", &private_key(key)?)?;
    let end = "</saml:Issuer>";
    Ok(STANDARD.encode(xml.replacen(end, &format!("{end}{signature}"), 1)))
}

fn verify(parameter: &str, message: &str, held: &Json) -> Result<Json, String> {
    if parameter == REQUEST.0 {
        verify_request(message, held)
    } else {
        verify_response(message, held)
    }
}

/// `xml` over both bindings: the verdicts, which must agree.
fn both_ways(parameter: &str, xml: &str, more: Json) -> Result<Json, String> {
    let query = query_with(parameter, xml, None, IDP_KEY)?;
    let redirected = verify(parameter, &query, &held("redirect", more.clone()));
    let posted = verify(parameter, &post_with(xml, IDP_KEY)?, &held("post", more));
    assert_eq!(redirected, posted);
    posted
}

#[test]
fn a_request_names_whose_sessions_end() -> Done {
    let read = both_ways("SAMLRequest", &request_xml(), json!({}))?;
    assert_eq!(
        read,
        json!({
            "id": "_l1", "issuer": IDP, "name_id": "ada", "name_id_format": "urn:f",
            "name_qualifier": "q", "sp_name_qualifier": "s",
            "session_indexes": ["_s1", "_s2"], "relay_state": null,
        })
    );
    let query = query_with("SAMLRequest", &request_xml(), Some("a b&c=é"), IDP_KEY)?;
    let read = verify_request(&query, &held("redirect", json!({})))?;
    assert_eq!(read["relay_state"], json!("a b&c=é"));

    let everywhere = request_xml().replace("samlp:SessionIndex", "samlp:Other");
    let read = both_ways("SAMLRequest", &everywhere, json!({}))?;
    assert_eq!(read["session_indexes"], json!([]));

    let index = "<samlp:SessionIndex>_s1</samlp:SessionIndex>";
    let sessions = |n: usize| request_xml().replacen(index, &index.repeat(n), 1);
    assert!(both_ways("SAMLRequest", &sessions(99), json!({})).is_ok());
    refused(
        both_ways("SAMLRequest", &sessions(100), json!({})),
        "names more than 100 sessions",
    );
    Ok(())
}

#[test]
fn a_response_says_whether_it_was_done() -> Done {
    let read = both_ways("SAMLResponse", &response_xml(), json!({}))?;
    assert_eq!(
        read,
        json!({
            "id": "_l1", "issuer": IDP, "in_response_to": "_req1", "partial": false,
            "relay_state": null,
        })
    );
    let status = format!("<samlp:StatusCode Value=\"{STATUS_SUCCESS}\"/>");
    let answered = |code: &str, inner: &str| {
        let told = format!(
            "<samlp:StatusCode Value=\"{code}\"><samlp:StatusCode Value=\"{inner}\"/>\
             </samlp:StatusCode>"
        );
        both_ways(
            "SAMLResponse",
            &response_xml().replace(&status, &told),
            json!({}),
        )
    };
    let responder = "urn:oasis:names:tc:SAML:2.0:status:Responder";
    for code in [STATUS_SUCCESS, responder] {
        assert_eq!(answered(code, STATUS_PARTIAL)?["partial"], json!(true));
    }
    assert_eq!(answered(STATUS_SUCCESS, "urn:x")?["partial"], json!(false));
    refused(
        answered(responder, "urn:denied"),
        "answered urn:oasis:names:tc:SAML:2.0:status:Responder (urn:denied)",
    );
    for id in [json!("_other"), json!(null)] {
        let result = both_ways("SAMLResponse", &response_xml(), json!({ "request_id": id }));
        let why = if id.is_null() {
            "expected request_id is required (the id Saml.logout_request returned)"
        } else {
            "answers another request"
        };
        refused(result, why);
    }
    let unasked = response_xml().replace(" InResponseTo=\"_req1\"", "");
    refused(
        both_ways("SAMLResponse", &unasked, json!({})),
        "answers another request",
    );
    Ok(())
}

#[test]
fn a_message_nobody_we_trust_signed_ends_nothing() -> Done {
    for (parameter, xml) in [
        ("SAMLRequest", request_xml()),
        ("SAMLResponse", response_xml()),
    ] {
        let forged = query_with(parameter, &xml, None, OTHER_KEY)?;
        refused(
            verify(parameter, &forged, &held("redirect", json!({}))),
            "the signature on the <query> does not verify",
        );
        refused(
            verify(
                parameter,
                &post_with(&xml, OTHER_KEY)?,
                &held("post", json!({})),
            ),
            "does not verify with the identity provider's certificate",
        );
        // Not signed at all.
        let unsigned = redirect_query(parameter, &xml, None)?;
        refused(
            verify(parameter, &unsigned, &held("redirect", json!({}))),
            "the message is not signed",
        );
        let half = format!("{unsigned}&SigAlg=x");
        refused(
            verify(parameter, &half, &held("redirect", json!({}))),
            "the message is not signed",
        );
        refused(
            verify(parameter, &STANDARD.encode(&xml), &held("post", json!({}))),
            "is not signed",
        );
        // Edited once signed.
        let posted = String::from_utf8(STANDARD.decode(post_with(&xml, IDP_KEY)?)?)?;
        let edited = posted.replacen("Version=\"2.0\"", "Version=\"2.0\" Consent=\"x\"", 1);
        let edited = STANDARD.encode(edited);
        refused(
            verify(parameter, &edited, &held("post", json!({}))),
            "was modified after it was signed",
        );
        // Signed twice.
        let start = posted.find("<ds:Signature ").ok_or("no signature")?;
        let end = posted.find("</ds:Signature>").ok_or("no end")? + "</ds:Signature>".len();
        let mut twice = posted.clone();
        twice.insert_str(end, &posted[start..end]);
        refused(
            verify(parameter, &STANDARD.encode(twice), &held("post", json!({}))),
            "an element carries more than one signature",
        );
        // The query's signature is no signature for a form.
        let signed = query_with(parameter, &xml, None, IDP_KEY)?;
        assert!(verify(parameter, &signed, &held("post", json!({}))).is_err());
    }
    Ok(())
}

#[test]
fn the_query_is_verified_as_it_was_sent() -> Done {
    let held = held("redirect", json!({}));
    let key = private_key(IDP_KEY)?;
    let query = query_with("SAMLRequest", &request_xml(), Some("a/b"), IDP_KEY)?;
    let signed = &query[..query.find("&Signature=").ok_or("no signature")?];

    // Another encoder's bytes: lowercase escapes, and a "/" left alone.
    let theirs = signed
        .replace("%2B", "%2b")
        .replace("%2F", "/")
        .replace("%3D", "%3d")
        .replace("%3A", "%3a");
    assert_ne!(theirs, signed);
    let signature =
        urlencoding::encode(&STANDARD.encode(key.sign_sha256(theirs.as_bytes())?)).into_owned();
    let sent = format!("{theirs}&Signature={signature}");
    assert_eq!(verify_request(&sent, &held)?["relay_state"], json!("a/b"));

    // Encoded again, it is no longer what was signed.
    let again = format!("{signed}&Signature={signature}");
    refused(verify_request(&again, &held), "does not verify");
    // Nor with another relay state, or none.
    let relay = "&RelayState=a%2Fb";
    assert!(query.contains(relay));
    for other in ["&RelayState=other", "&RelayState=", ""] {
        refused(
            verify_request(&query.replacen(relay, other, 1), &held),
            "does not verify",
        );
    }
    // The order they come in, and parameters of the application, are free.
    let parts: Vec<&str> = query
        .split('&')
        .rev()
        .chain(["theme=dark", "flag"])
        .collect();
    assert!(verify_request(&parts.join("&"), &held).is_ok());

    for name in ["SAMLRequest", "RelayState", "SigAlg", "Signature"] {
        refused(
            verify_request(&format!("{query}&{name}=x"), &held),
            &format!("the query gives {name} more than once"),
        );
    }
    refused(
        verify_request("SigAlg=a&Signature=b", &held),
        "the query has no SAMLRequest",
    );
    // A response is not looked for where a request is.
    refused(
        verify_request(&query.replacen("SAMLRequest", "SAMLResponse", 1), &held),
        "the query has no SAMLRequest",
    );
    Ok(())
}

#[test]
fn a_query_is_read_with_the_algorithms_it_names() -> Done {
    let sent = |algorithm: &str, hash: &str| -> Result<String, String> {
        let key = private_key(IDP_KEY)?;
        let query = format!(
            "{}&SigAlg={}",
            redirect_query("SAMLRequest", &request_xml(), None)?,
            urlencoding::encode(algorithm)
        );
        let signature = STANDARD.encode(key.sign(query.as_bytes(), hash)?);
        Ok(format!(
            "{query}&Signature={}",
            urlencoding::encode(&signature)
        ))
    };
    let held = held("redirect", json!({}));
    assert!(verify_request(&sent(RSA_SHA256, "sha256")?, &held).is_ok());
    let sha512 = "http://www.w3.org/2001/04/xmldsig-more#rsa-sha512";
    assert!(verify_request(&sent(sha512, "sha512")?, &held).is_ok());
    refused(
        verify_request(&sent(sha512, "sha256")?, &held),
        "does not verify",
    );
    refused(
        verify_request(
            &sent("http://www.w3.org/2000/09/xmldsig#rsa-sha1", "sha256")?,
            &held,
        ),
        "the signature uses SHA-1",
    );

    let query = sent(RSA_SHA256, "sha256")?;
    let encoding = |uri: &str| format!("{query}&SAMLEncoding={}", urlencoding::encode(uri));
    assert!(verify_request(&encoding(DEFLATE), &held).is_ok());
    refused(
        verify_request(&encoding("urn:other"), &held),
        "unsupported SAMLEncoding",
    );
    refused(
        verify_request(&query.replacen("&Signature=", "&Signature=!", 1), &held),
        "the signature is not valid base64",
    );
    refused(
        verify_request(&query.replacen("&Signature=", "&Signature=%FF", 1), &held),
        "Signature is not UTF-8",
    );
    Ok(())
}

/// The message `xml` edited, then signed: only the check named refuses it.
fn edited((parameter, _): (&str, &str), from: &str, to: &str) -> Result<Json, String> {
    let xml = if parameter == "SAMLRequest" {
        request_xml()
    } else {
        response_xml()
    };
    let changed = xml.replacen(from, to, 1);
    assert_ne!(changed, xml, "nothing was edited");
    both_ways(parameter, &changed, json!({}))
}

#[test]
fn a_message_is_for_us_and_from_them() {
    for message in [REQUEST, RESPONSE] {
        let name = message.1;
        refused(
            edited(message, SLO, "https://other.test/slo"),
            &format!("the <{name}> is addressed to another destination"),
        );
        // Left out, as some identity providers do.
        assert!(edited(message, &format!(" Destination=\"{SLO}\""), "").is_ok());
        refused(
            edited(message, IDP, "https://other.test"),
            &format!("the <{name}> comes from another identity provider"),
        );
        refused(
            edited(
                message,
                &format!("<saml:Issuer>{IDP}</saml:Issuer>"),
                "<saml:Issuer>i</saml:Issuer><saml:Issuer>i</saml:Issuer>",
            ),
            &format!("<{name}> has 2 <Issuer>"),
        );
        refused(
            edited(message, "Version=\"2.0\"", "Version=\"1.1\""),
            &format!("the <{name}> is not SAML 2.0"),
        );
        refused(
            edited(message, " IssueInstant=", " Other="),
            &format!("the <{name}> has no IssueInstant"),
        );
    }
    refused(edited(REQUEST, ">ada<", "> <"), "the NameID is empty");
    refused(
        edited(
            REQUEST,
            "</samlp:LogoutRequest>",
            "<saml:NameID>eve</saml:NameID></samlp:LogoutRequest>",
        ),
        "<LogoutRequest> has 2 <NameID>",
    );
}

#[test]
fn any_issuer_is_a_choice() -> Done {
    let xml = request_xml().replace(IDP, "https://other.test");
    let any = json!({"idp_entity_id": null, "any_issuer": true});
    assert!(both_ways("SAMLRequest", &xml, any).is_ok());
    Ok(())
}

#[test]
fn a_message_needs_an_id_of_its_own() -> Done {
    // Only a query can carry one without: an XML signature refers to it.
    for id in ["", " ID=\"\""] {
        let xml = request_xml().replacen(" ID=\"_l1\"", id, 1);
        let query = query_with("SAMLRequest", &xml, None, IDP_KEY)?;
        refused(
            verify_request(&query, &held("redirect", json!({}))),
            "the <LogoutRequest> has no ID",
        );
    }
    let twice = request_xml().replacen("<saml:NameID ", "<saml:NameID ID=\"_l1\" ", 1);
    let query = query_with("SAMLRequest", &twice, None, IDP_KEY)?;
    refused(
        verify_request(&query, &held("redirect", json!({}))),
        "the id '_l1' appears more than once",
    );
    Ok(())
}

#[test]
fn a_message_is_accepted_for_five_minutes() {
    let at = |parameter: &str, xml: &str, now: i64, skew: i64| {
        both_ways(parameter, xml, json!({"now": now, "clock_skew": skew}))
    };
    let lasting = request_xml().replace(&format!(" NotOnOrAfter=\"{}\"", instant(NOW + 200)), "");
    for (parameter, xml) in [("SAMLRequest", lasting), ("SAMLResponse", response_xml())] {
        for skew in [0, 60] {
            assert!(at(parameter, &xml, NOW - skew, skew).is_ok());
            refused(
                at(parameter, &xml, NOW - skew - 1, skew),
                "is not valid yet",
            );
            assert!(at(parameter, &xml, NOW + 299 + skew, skew).is_ok());
            refused(at(parameter, &xml, NOW + 300 + skew, skew), "has expired");
        }
    }
    // Sooner, when a request says so.
    for skew in [0, 60] {
        assert!(at("SAMLRequest", &request_xml(), NOW + 199 + skew, skew).is_ok());
        refused(
            at("SAMLRequest", &request_xml(), NOW + 200 + skew, skew),
            "has expired",
        );
    }
}

#[test]
fn a_message_is_the_one_expected_and_no_larger_than_it_should() -> Done {
    // Signed by the identity provider, and not what was asked for.
    let query = query_with("SAMLRequest", &response_xml(), None, IDP_KEY)?;
    refused(
        verify_request(&query, &held("redirect", json!({}))),
        "the document is not a SAML LogoutRequest",
    );
    refused(
        verify_response(
            &post_with(&request_xml(), IDP_KEY)?,
            &held("post", json!({})),
        ),
        "the document is not a SAML LogoutResponse",
    );
    let other = request_xml().replace(SAMLP_NS, "urn:other");
    let query = query_with("SAMLRequest", &other, None, IDP_KEY)?;
    refused(
        verify_request(&query, &held("redirect", json!({}))),
        "not a SAML LogoutRequest",
    );
    refused(
        verify_request("PGE", &held("post", json!({}))),
        "the message is not valid base64",
    );
    refused(
        verify_request(&STANDARD.encode("<a"), &held("post", json!({}))),
        "the message is not XML",
    );
    refused(
        verify_request(&STANDARD.encode([0xff, 0xfe]), &held("post", json!({}))),
        "the message is not UTF-8",
    );

    // A deflated message is small until it is inflated.
    let padded = |len: usize| {
        let xml = request_xml();
        format!("{xml}{}", " ".repeat(len - xml.len()))
    };
    let redirect = held("redirect", json!({}));
    let fits = query_with("SAMLRequest", &padded(MAX_RESPONSE_BYTES), None, IDP_KEY)?;
    assert!(fits.len() < 10_000 && verify_request(&fits, &redirect).is_ok());
    let over = query_with(
        "SAMLRequest",
        &padded(MAX_RESPONSE_BYTES + 1),
        None,
        IDP_KEY,
    )?;
    refused(verify_request(&over, &redirect), "the message is too large");

    let long = |len: usize| "x".repeat(len);
    for (binding, at_most) in [
        ("redirect", "the query has no SAMLRequest"),
        ("post", "the message is not"),
    ] {
        let held = held(binding, json!({}));
        refused(verify_request(&long(MAX_RESPONSE_BYTES), &held), at_most);
        for more in [1, 2] {
            refused(
                verify_request(&long(MAX_RESPONSE_BYTES + more), &held),
                "the message is too large",
            );
        }
    }
    Ok(())
}

#[test]
fn what_a_message_is_held_to_is_said() {
    for (option, why) in [
        (json!({"binding": null}), "binding is required"),
        (
            json!({"binding": "soap"}),
            "binding must be redirect or post",
        ),
        (json!({"slo_url": null}), "expected slo_url is required"),
        (json!({"certificate": null}), "certificates is required"),
        (json!({"idp_entity_id": null}), "idp_entity_id is required"),
        (json!({"private_key": "x"}), "private_key: "),
    ] {
        refused(verify_request("", &held("redirect", option.clone())), why);
        refused(verify_response("", &held("redirect", option)), why);
    }
}

#[test]
fn an_encrypted_subject_is_read() -> Done {
    let xml = request_xml();
    let start = xml.find("<saml:NameID ").ok_or("no NameID")?;
    let end = xml.find("<samlp:SessionIndex>").ok_or("no session")?;
    let sealed = encryption::seal(&xml[start..end], SP_CERT, None)?;
    let sealed = format!("<saml:EncryptedID>{sealed}</saml:EncryptedID>");
    let hidden = xml.replacen(&xml[start..end], &sealed, 1);
    let read = both_ways("SAMLRequest", &hidden, json!({"private_key": SP_KEY}))?;
    assert_eq!(read["name_id"], json!("ada"));
    assert_eq!(read["name_id_format"], json!("urn:f"));
    refused(
        both_ways("SAMLRequest", &hidden, json!({})),
        "the <EncryptedID> is encrypted and no private_key was given",
    );
    let both = xml.replacen("<saml:NameID ", &format!("{sealed}<saml:NameID "), 1);
    refused(
        both_ways("SAMLRequest", &both, json!({"private_key": SP_KEY})),
        "the <LogoutRequest> names more than one subject",
    );
    Ok(())
}

// --- what this side sends ---------------------------------------------------

/// The query of `sent`, read as the identity provider would: with this
/// service provider's certificate, at its own address.
fn read_by_them(sent: &Json, more: Json) -> Result<(String, Json), String> {
    let url = sent["url"].as_str().unwrap_or_default();
    let (to, query) = url.split_once('?').ok_or("no query")?;
    let mut opts = json!({
        "certificate": SP_CERT, "idp_entity_id": SP, "slo_url": IDP_SLO, "binding": "redirect",
    });
    for (key, value) in more.as_object().into_iter().flatten() {
        opts[key] = value.clone();
    }
    assert_eq!(to, IDP_SLO);
    Ok((query.to_string(), opts))
}

#[test]
fn a_request_we_send_is_one_we_would_accept() -> Done {
    let asked = json!({
        "idp_slo_url": IDP_SLO, "sp_entity_id": SP, "private_key": SP_KEY, "name_id": "a<b",
        "name_id_format": "urn:f", "name_qualifier": "q", "sp_name_qualifier": "s",
        "session_index": "_s&1", "relay_state": "/back",
    });
    let sent = request(&asked)?;
    let (query, held) = read_by_them(&sent, json!({}))?;
    let read = verify_request(&query, &held)?;
    assert_eq!(
        read,
        json!({
            "id": sent["id"], "issuer": SP, "name_id": "a<b", "name_id_format": "urn:f",
            "name_qualifier": "q", "sp_name_qualifier": "s", "session_indexes": ["_s&1"],
            "relay_state": "/back",
        })
    );
    let xml = sent["xml"].as_str().unwrap_or_default();
    assert!(xml.contains(&format!("Reason=\"{LOGOUT_USER}\"")));
    let document = parse_document(xml)?;
    let root = Scoped::root(&document);
    let lasts = optional_instant(&root, "NotOnOrAfter")?.unwrap_or_default()
        - optional_instant(&root, "IssueInstant")?.unwrap_or_default();
    assert!((300..=301).contains(&lasts), "{lasts}");
    assert_ne!(request(&asked)?["id"], sent["id"]);

    // The least it can say.
    let bare = json!({
        "idp_slo_url": format!("{IDP_SLO}?tenant=1"), "sp_entity_id": SP, "private_key": SP_KEY,
        "name_id": "ada", "session_indexes": ["1", "2"],
    });
    let sent = request(&bare)?;
    assert!(sent["url"]
        .as_str()
        .is_some_and(|u| u.contains("?tenant=1&SAMLRequest=")));
    let to = format!("{IDP_SLO}?tenant=1");
    let (query, held) = read_by_them(&sent, json!({ "slo_url": to }))?;
    let read = verify_request(&query, &held)?;
    assert_eq!(read["session_indexes"], json!(["1", "2"]));
    assert_eq!(read["name_id_format"], json!(null));

    for (option, why) in [
        ("idp_slo_url", "idp_slo_url is required"),
        ("sp_entity_id", "sp_entity_id is required"),
        ("private_key", "private_key is required"),
        ("name_id", "name_id is required"),
    ] {
        let mut without = asked.clone();
        without[option] = json!(null);
        refused(request(&without), why);
    }
    let mut long = asked.clone();
    long["relay_state"] = json!("x".repeat(81));
    refused(request(&long), "longer than the 80 bytes");
    Ok(())
}

#[test]
fn a_response_we_send_is_one_we_would_accept() -> Done {
    let asked = json!({
        "idp_slo_url": IDP_SLO, "sp_entity_id": SP, "private_key": SP_KEY,
        // Theirs, returned as it came.
        "in_response_to": "_l\"1", "relay_state": "x".repeat(200),
    });
    let sent = response(&asked)?;
    let (query, held) = read_by_them(&sent, json!({"request_id": "_l\"1"}))?;
    assert_eq!(
        verify_response(&query, &held)?,
        json!({
            "id": sent["id"], "issuer": SP, "in_response_to": "_l\"1", "partial": false,
            "relay_state": "x".repeat(200),
        })
    );
    for option in [
        "idp_slo_url",
        "sp_entity_id",
        "private_key",
        "in_response_to",
    ] {
        let mut without = asked.clone();
        without[option] = json!(null);
        refused(response(&without), &format!("{option} is required"));
    }
    Ok(())
}
