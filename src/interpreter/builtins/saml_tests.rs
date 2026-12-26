//! What `Saml.verify_response` checks, one check at a time: each response is
//! edited, then signed, so that only the check can refuse it.

use super::tests::*;
use super::*;

type Done = Result<(), Box<dyn std::error::Error>>;

/// An unsigned response, edited, then signed on its assertion.
fn signed(edit: impl Fn(&str) -> String) -> String {
    let xml = unsigned_xml();
    let edited = edit(&xml);
    assert_ne!(edited, xml, "nothing was edited");
    sign_assertion(&edited)
}

/// One text of the response for another.
fn with(from: &str, to: &str) -> String {
    signed(|xml| xml.replacen(from, to, 1))
}

fn at(now: i64) -> Result<Expected, String> {
    expected(json!({ "now": now }))
}

/// `response` under a clock without skew, at each side of a limit.
fn turns(response: &str, accepted: i64, refused_at: i64, why: &str) -> Done {
    let strict = |now| expected(json!({"now": now, "clock_skew": 0}));
    verify_response(response, &strict(accepted)?)?;
    refused(verify_response(response, &strict(refused_at)?), why);
    Ok(())
}

const CONFIRMATION: &str = "<saml:SubjectConfirmationData ";
const CONDITIONS: &str = "<saml:Conditions ";

fn limit(name: &str, unix: i64) -> String {
    format!("{name}=\"{}\"", instant(unix))
}

/// The `NotOnOrAfter` of the confirmation and the one of the conditions.
fn ends(xml: &str, confirmation: i64, conditions: i64) -> String {
    let old = limit("NotOnOrAfter", NOW + 300);
    let (head, tail) = xml.split_at(xml.find(CONDITIONS).unwrap_or_default());
    format!(
        "{}{}",
        head.replace(&old, &limit("NotOnOrAfter", confirmation)),
        tail.replace(&old, &limit("NotOnOrAfter", conditions))
    )
}

#[test]
fn the_subject_confirmation_is_held_to_its_period() -> Done {
    let ended = signed(|xml| ends(xml, NOW + 50, NOW + 900));
    turns(&ended, NOW + 49, NOW + 50, "the assertion has expired")?;

    let begins = format!("{CONFIRMATION}{} ", limit("NotBefore", NOW + 20));
    let begun = with(CONFIRMATION, &begins);
    turns(&begun, NOW + 20, NOW + 19, "the assertion is not valid yet")?;

    // The skew is for the clock to be late, or early.
    verify_response(&ended, &at(NOW + 50 + 119)?)?;
    refused(verify_response(&ended, &at(NOW + 50 + 120)?), "expired");
    let later = with(
        CONFIRMATION,
        &format!("{CONFIRMATION}{} ", limit("NotBefore", NOW + 200)),
    );
    verify_response(&later, &at(NOW + 80)?)?;
    refused(verify_response(&later, &at(NOW + 79)?), "not valid yet");
    Ok(())
}

#[test]
fn the_conditions_are_held_to_their_period() -> Done {
    let ended = signed(|xml| ends(xml, NOW + 900, NOW + 50));
    turns(&ended, NOW + 49, NOW + 50, "the assertion has expired")?;
    verify_response(&ended, &at(NOW + 50 + 119)?)?;
    refused(verify_response(&ended, &at(NOW + 50 + 120)?), "expired");

    let old = limit("NotBefore", NOW);
    let begun = with(&old, &limit("NotBefore", NOW + 20));
    turns(&begun, NOW + 20, NOW + 19, "the assertion is not valid yet")?;
    let later = with(&old, &limit("NotBefore", NOW + 200));
    verify_response(&later, &at(NOW + 80)?)?;
    refused(verify_response(&later, &at(NOW + 79)?), "not valid yet");

    // Neither limit has to be stated here.
    verify(&with(&format!("{CONDITIONS}{old} "), CONDITIONS))?;
    Ok(())
}

#[test]
fn a_confirmation_must_be_a_bearer_s_and_complete() -> Done {
    let data = format!("{CONFIRMATION}{} ", limit("NotOnOrAfter", NOW + 300));
    for (from, to, why) in [
        (
            BEARER,
            "urn:oasis:names:tc:SAML:2.0:cm:sender-vouches",
            "the subject has no bearer confirmation",
        ),
        (
            "SubjectConfirmationData ",
            "Other ",
            "has no SubjectConfirmationData",
        ),
        (data.as_str(), CONFIRMATION, "has no NotOnOrAfter"),
        (
            "Recipient=\"https://app.test/",
            "Recipient=\"https://other.test/",
            "addressed to another recipient",
        ),
        ("Recipient=", "Other=", "addressed to another recipient"),
        (
            "NotOnOrAfter=\"2",
            "NotOnOrAfter=\"x2",
            "NotOnOrAfter is not a timestamp",
        ),
    ] {
        refused(verify(&with(from, to)), why);
    }

    // One that does not hold does not hide one that does.
    let bad = format!(
        "<saml:SubjectConfirmation Method=\"{BEARER}\">\
         <saml:SubjectConfirmationData Recipient=\"https://other.test\"/>\
         </saml:SubjectConfirmation><saml:SubjectConfirmation "
    );
    verify(&with("<saml:SubjectConfirmation ", &bad))?;
    Ok(())
}

/// The response with the requests its envelope and its confirmation answer.
fn answering(envelope: Option<&str>, confirmation: Option<&str>) -> String {
    let says = |id: Option<&str>| id.map_or(String::new(), |id| format!(" InResponseTo=\"{id}\""));
    let xml = unsigned_xml();
    let old = says(Some("_req1"));
    let (head, tail) = xml.split_at(xml.find(CONFIRMATION).unwrap_or_default());
    sign_assertion(&format!(
        "{}{}",
        head.replace(&old, &says(envelope)),
        tail.replace(&old, &says(confirmation))
    ))
}

#[test]
fn the_envelope_and_the_confirmation_each_answer_the_request() -> Done {
    let (ours, other) = (Some("_req1"), Some("_other"));
    verify(&answering(ours, ours))?;
    // The envelope may say nothing; the signed confirmation may not.
    verify(&answering(None, ours))?;
    refused(
        verify(&answering(other, ours)),
        "the response answers another request",
    );
    for confirmation in [other, None] {
        refused(
            verify(&answering(ours, confirmation)),
            "the assertion answers another request",
        );
    }

    let unsolicited = expected(json!({"request_id": null, "allow_unsolicited": true}))?;
    let check = |response: String| verify_response(&response, &unsolicited);
    check(answering(None, None))?;
    refused(
        check(answering(ours, None)),
        "the response answers a request, and none was expected",
    );
    refused(
        check(answering(None, ours)),
        "the assertion answers a request, and none was expected",
    );
    Ok(())
}

#[test]
fn every_audience_restriction_must_name_us() -> Done {
    let ours = format!(
        "<saml:AudienceRestriction><saml:Audience>{SP}</saml:Audience></saml:AudienceRestriction>"
    );
    let other = ours.replace(SP, "https://other.test");
    refused(verify(&with(&ours, "")), "names no audience");
    for both in [format!("{ours}{other}"), format!("{other}{ours}")] {
        refused(verify(&with(&ours, &both)), "another audience");
    }
    let among = format!("<saml:Audience>https://other.test</saml:Audience><saml:Audience>{SP}<");
    verify(&with(&format!("<saml:Audience>{SP}<"), &among))?;
    Ok(())
}

#[test]
fn the_envelope_and_the_assertion_are_what_they_say() -> Done {
    let issuer = format!("<saml:Issuer>{IDP}</saml:Issuer>");
    let name_id = "ada@example.com</saml:NameID>";
    for (from, to, why) in [
        (
            "ID=\"_r1\" Version=\"2.0\"",
            "ID=\"_r1\" Version=\"1.1\"",
            "the response is not SAML 2.0",
        ),
        (
            "ID=\"_a1\" Version=\"2.0\"",
            "ID=\"_a1\" Version=\"1.1\"",
            "the assertion is not SAML 2.0",
        ),
        (
            "<samlp:StatusCode ",
            "<samlp:Status2 ",
            "<Status> has no <StatusCode>",
        ),
        (name_id, " </saml:NameID>", "the NameID is empty"),
        (
            "<saml:SubjectConfirmation ",
            "<saml:EncryptedID/><saml:SubjectConfirmation ",
            "the <Subject> names more than one subject",
        ),
        (
            "<saml:Conditions ",
            "<saml:Conditions/><saml:Conditions ",
            "<Assertion> has 2 <Conditions>",
        ),
        (
            "ID=\"_r1\"",
            "ID=\"_a1\"",
            "the id '_a1' appears more than once",
        ),
        (
            "<samlp:Status>",
            "<samlp:Status><samlp:x y:z=\"1\"/>",
            "the namespace prefix 'y' is used without a declaration",
        ),
    ] {
        refused(verify(&with(from, to)), why);
    }
    // The envelope's issuer is not the one that is read.
    assert_eq!(
        verify(&with(
            &issuer,
            "<saml:Issuer>https://other.test</saml:Issuer>"
        ))?["issuer"],
        json!(IDP)
    );
    // `xml:` needs no declaration.
    verify(&with("<samlp:Status>", "<samlp:Status xml:lang=\"en\">"))?;

    // What the provider says of a failure is passed on.
    let code = "urn:oasis:names:tc:SAML:2.0:status:Success\"/>";
    let inner = "urn:x:Responder\"><samlp:StatusCode Value=\"urn:x:AuthnFailed\"/>\
                 </samlp:StatusCode>";
    refused(
        verify(&with(code, inner)),
        "answered urn:x:Responder (urn:x:AuthnFailed)",
    );
    Ok(())
}

#[test]
fn a_signed_response_states_its_destination_and_an_unsigned_one_may() -> Done {
    let destination = format!(" Destination=\"{ACS}\"");
    verify(&with(&destination, ""))?;

    let key = private_key(IDP_KEY)?;
    let sign_response = |xml: &str| -> Result<String, String> {
        let signature = signature_for(xml, "_r1", &key)?;
        Ok(STANDARD.encode(xml.replacen(
            "<samlp:Status>",
            &format!("{signature}<samlp:Status>"),
            1,
        )))
    };
    verify(&sign_response(&unsigned_xml())?)?;
    let none = sign_response(&unsigned_xml().replacen(&destination, "", 1))?;
    refused(verify(&none), "the signed response has no Destination");

    // Two signatures on an element: neither is taken.
    let twice = |id: &str, before: &str| -> Result<String, String> {
        let xml = unsigned_xml();
        let signature = signature_for(&xml, id, &key)?;
        let two = format!("{signature}{signature}{before}");
        Ok(STANDARD.encode(xml.replacen(before, &two, 1)))
    };
    for (id, before) in [("_r1", "<samlp:Status>"), ("_a1", "<saml:Subject>")] {
        refused(verify(&twice(id, before)?), "more than one signature");
    }
    Ok(())
}

#[test]
fn the_session_and_the_context_are_returned() -> Done {
    let statement = "<saml:AuthnStatement ";
    let ends = format!("{statement}{} ", limit("SessionNotOnOrAfter", NOW + 60));
    let response = with(statement, &ends);
    let verified = verify(&response)?;
    assert_eq!(verified["session_expires_at"], json!(NOW + 60));
    assert_eq!(
        verified["authn_context"],
        json!("urn:oasis:names:tc:SAML:2.0:ac:classes:PasswordProtectedTransport")
    );
    let over = "the identity provider's session has expired";
    turns(&response, NOW + 59, NOW + 60, over)?;
    verify_response(&response, &at(NOW + 60 + 119)?)?;
    refused(verify_response(&response, &at(NOW + 60 + 120)?), over);

    let named = verify(&issue(json!({"session_index": "s-9"})))?;
    assert_eq!(named["session_index"], json!("s-9"));
    assert_eq!(named["session_expires_at"], Json::Null);
    assert_eq!(named["assertion_id"], json!("_a1"));

    let without = verify(&signed(|xml| {
        let from = xml.find(statement).unwrap_or_default();
        let end = "</saml:AuthnStatement>";
        let to = xml.find(end).unwrap_or_default() + end.len();
        format!("{}{}", &xml[..from], &xml[to..])
    }))?;
    for key in ["session_index", "session_expires_at", "authn_context"] {
        assert_eq!(without[key], Json::Null, "{key}");
    }
    Ok(())
}

#[test]
fn attributes_said_twice_are_joined() -> Done {
    let more = "<saml:AttributeStatement><saml:Attribute><saml:AttributeValue>lost\
                </saml:AttributeValue></saml:Attribute><saml:Attribute Name=\"groups\">\
                <saml:AttributeValue> third </saml:AttributeValue></saml:Attribute>\
                </saml:AttributeStatement></saml:Assertion>";
    let verified = verify(&with("</saml:Assertion>", more))?;
    assert_eq!(
        verified["attributes"],
        json!({"email": ["ada@example.com"], "groups": ["admin", "staff", "third"]})
    );
    Ok(())
}

#[test]
fn a_modulus_is_measured_in_bits() {
    for (bytes, bits) in [
        (&[][..], 0),
        (&[0, 0], 0),
        (&[1], 1),
        (&[0, 0x7f], 7),
        (&[0, 0x80, 0], 16),
        (&[0x1f, 0, 0], 21),
    ] {
        assert_eq!(bit_length(bytes), bits, "{bytes:?}");
    }
}

#[test]
fn a_certificate_is_current_up_to_its_last_second() -> Done {
    let key = certificate_key(IDP_CERT)?;
    for (now, current, expired) in [
        (key.not_before - 1, false, false),
        (key.not_before, true, false),
        (key.not_after, true, false),
        (key.not_after + 1, false, true),
    ] {
        let response = issue(json!({ "now": now }));
        let verified = verify_response(&response, &at(now)?)?;
        assert_eq!(verified["certificate_expired"], json!(expired), "{now}");
        let strict = expected(json!({"now": now, "require_valid_certificate": true}))?;
        assert_eq!(
            verify_response(&response, &strict).is_ok(),
            current,
            "{now}"
        );
    }
    Ok(())
}

// --- the signature ---------------------------------------------------------

/// The unsigned response, with a signature whose `SignedInfo` was edited
/// before the key signed it.
fn signed_with(edit: impl Fn(&str) -> String) -> Result<String, String> {
    signed_over(&unsigned_xml(), edit)
}

fn signed_over(xml: &str, edit: impl Fn(&str) -> String) -> Result<String, String> {
    let key = private_key(IDP_KEY)?;
    let made = signature_for(xml, "_a1", &key)?;
    let end = "</ds:SignedInfo>";
    let from = made.find("<ds:SignedInfo>").unwrap_or_default();
    let to = made.find(end).unwrap_or_default() + end.len();
    let signature = sign_info(&edit(&made[from..to]), &key)?;
    let subject = "<saml:Subject>";
    Ok(STANDARD.encode(xml.replacen(subject, &format!("{signature}{subject}"), 1)))
}

#[test]
fn a_signature_is_made_the_one_way_that_is_read() -> Done {
    verify(&signed_with(str::to_string)?)?;

    let method = format!("<ds:CanonicalizationMethod Algorithm=\"{EXC_C14N}\"/>");
    let transform = format!("<ds:Transform Algorithm=\"{EXC_C14N}\"/>");
    let inclusive = "http://www.w3.org/TR/2001/REC-xml-c14n-20010315";
    let shape = "is not a CanonicalizationMethod, a SignatureMethod and one <Reference>";
    for (from, to, why) in [
        (
            method.as_str(),
            format!("<ds:CanonicalizationMethod Algorithm=\"{inclusive}\"/>"),
            "unsupported canonicalization http://www.w3.org/TR",
        ),
        (
            method.as_str(),
            "<ds:CanonicalizationMethod/>".to_string(),
            "<CanonicalizationMethod> has no Algorithm",
        ),
        (method.as_str(), "<ds:Other/>".to_string(), shape),
        (method.as_str(), String::new(), shape),
        ("<ds:SignatureMethod ", "<ds:Other ".to_string(), shape),
        (
            transform.as_str(),
            format!("<ds:Transform Algorithm=\"{inclusive}\"/>"),
            "unsupported transform http://www.w3.org/TR",
        ),
        (
            transform.as_str(),
            transform.repeat(2),
            "more than two transforms",
        ),
        (
            "xmldsig-more#rsa-sha256",
            "xmldsig-more#rsa-sha384".to_string(),
            "unsupported signature algorithm",
        ),
        (
            "xmlenc#sha256",
            "xmlenc#sha384".to_string(),
            "unsupported digest algorithm",
        ),
        (
            "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256",
            "http://www.w3.org/2000/09/xmldsig#rsa-sha1".to_string(),
            "the signature uses SHA-1",
        ),
        (
            "http://www.w3.org/2001/04/xmlenc#sha256",
            "http://www.w3.org/2000/09/xmldsig#sha1".to_string(),
            "the digest uses SHA-1",
        ),
        (
            "URI=\"#_a1\"",
            "URI=\"#_r1\"".to_string(),
            "does not reference the <Assertion> that carries it",
        ),
        (
            "URI=\"#_a1\"",
            "URI=\"\"".to_string(),
            "does not reference the <Assertion> that carries it",
        ),
        (
            "<ds:DigestValue>",
            "<ds:DigestValue>!".to_string(),
            "DigestValue is not valid base64",
        ),
    ] {
        let response = signed_with(|info| {
            let edited = info.replacen(from, &to, 1);
            assert_ne!(edited, info, "{from}");
            edited
        })?;
        refused(verify(&response), why);
    }
    // The third part by name.
    let third = signed_with(|info| info.replace("ds:Reference", "ds:Other"))?;
    refused(verify(&third), shape);
    // An assertion without an ID cannot be referenced.
    for id in ["", " ID=\"\""] {
        let signed = STANDARD.decode(issue(json!({})))?;
        let bare = String::from_utf8(signed)?.replacen(" ID=\"_a1\"", id, 1);
        refused(
            verify(&STANDARD.encode(bare)),
            "the signed <Assertion> has no ID",
        );
    }
    Ok(())
}

#[test]
fn each_hash_is_the_one_its_name_says() {
    let hex = |algorithm| crate::interpreter::builtins::hex::encode(&digest(algorithm, b"abc"));
    assert_eq!(hex("sha1"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    assert!(hex("sha256").starts_with("ba7816bf8f01cfea414140de5dae2223"));
    assert!(hex("sha512").starts_with("ddaf35a193617abacc417349ae204131"));
    for (uri, name) in [
        (
            "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256",
            "sha256",
        ),
        (
            "http://www.w3.org/2001/04/xmldsig-more#rsa-sha512",
            "sha512",
        ),
        ("http://www.w3.org/2000/09/xmldsig#rsa-sha1", "sha1"),
    ] {
        assert_eq!(signature_hash_of(uri, true), Ok(name));
    }
    for (uri, name) in [
        ("http://www.w3.org/2001/04/xmlenc#sha256", "sha256"),
        ("http://www.w3.org/2001/04/xmlenc#sha512", "sha512"),
        ("http://www.w3.org/2000/09/xmldsig#sha1", "sha1"),
    ] {
        assert_eq!(digest_hash_of(uri, true), Ok(name));
    }
    assert!(exclusive_c14n(EXC_C14N, "x").is_ok());
    assert!(exclusive_c14n(EXC_C14N_COMMENTS, "x").is_ok());
    assert!(exclusive_c14n("", "x").is_err());
}

/// A signature with SHA-512 and one with SHA-1, each under what it needs.
#[test]
fn a_digest_is_taken_with_the_hash_it_names() -> Done {
    let xml = unsigned_xml();
    let document = parse_document(&xml)?;
    let root = Scoped::root(&document);
    let target = find_with_id(root, "_a1").ok_or("no assertion")?;
    let canonical = target.canonical(&BTreeSet::new(), None);
    let sha256 = STANDARD.encode(digest("sha256", canonical.as_bytes()));
    for (name, uri) in [
        ("sha512", "http://www.w3.org/2001/04/xmlenc#sha512"),
        ("sha1", "http://www.w3.org/2000/09/xmldsig#sha1"),
    ] {
        let value = STANDARD.encode(digest(name, canonical.as_bytes()));
        let response = signed_over(&xml, |info| {
            info.replace(&sha256, &value)
                .replace("http://www.w3.org/2001/04/xmlenc#sha256", uri)
        })?;
        let lenient = expected(json!({"allow_sha1": true}))?;
        verify_response(&response, &lenient)?;
        assert_eq!(verify(&response).is_ok(), name == "sha512");
    }
    Ok(())
}

/// What is signed, letter for letter: a signer and a verifier that share a
/// mistake agree with each other, not with an identity provider.
#[test]
fn the_canonical_form_declares_what_it_inherits() -> Done {
    let xml = "<a:r xmlns:a=\"urn:a\" xmlns:b=\"urn:b\" xmlns:c=\"urn:c\">\
               <a:mid xmlns:b=\"urn:b2\"><b:x ID=\"_x\" z=\"1\" a:y=\"2\"><b:n/></b:x></a:mid></a:r>";
    let document = parse_document(xml)?;
    let target = find_with_id(Scoped::root(&document), "_x").ok_or("no element")?;
    assert_eq!(
        target.canonical(&BTreeSet::new(), None),
        "<b:x xmlns:a=\"urn:a\" xmlns:b=\"urn:b2\" ID=\"_x\" z=\"1\" a:y=\"2\"><b:n></b:n></b:x>"
    );
    // A prefix on the list is declared though nothing uses it.
    let listed = BTreeSet::from(["c".to_string()]);
    assert!(target
        .canonical(&listed, None)
        .contains("xmlns:c=\"urn:c\""));
    assert!(target.is("urn:b2", "x"));
    assert!(!target.is("urn:b", "x") && !target.is("urn:b2", "y"));
    assert_eq!(target.inherited.lookup("c"), Some("urn:c"));
    assert_eq!(target.inherited.lookup("d"), None);
    assert!(target
        .inherited
        .lookup("xml")
        .is_some_and(|uri| uri.ends_with("namespace")));

    // An attribute of a namespace is not the one SAML means.
    let prefixed = parse_document("<a xmlns:p=\"urn:p\" p:ID=\"other\" ID=\"mine\"/>")?;
    assert_eq!(Scoped::root(&prefixed).attr("ID"), Some("mine"));
    let only = parse_document("<a xmlns:p=\"urn:p\" p:ID=\"other\"/>")?;
    assert_eq!(Scoped::root(&only).attr("ID"), None);
    let missing = signature_for("<a/>", "_x", &private_key(IDP_KEY)?).err();
    assert_eq!(missing.as_deref(), Some("no element with ID _x"));
    Ok(())
}

#[test]
fn a_prefix_list_names_at_most_sixty_four() -> Done {
    let listed = |list: &str| -> Result<BTreeSet<String>, String> {
        let xml = format!(
            "<t><ec:InclusiveNamespaces xmlns:ec=\"{EXC_C14N}\" PrefixList=\"{list}\"/></t>"
        );
        inclusive_prefixes(&Scoped::root(&parse_document(&xml)?))
    };
    assert_eq!(
        listed(" xs  #default ")?,
        BTreeSet::from([String::new(), "xs".to_string()])
    );
    assert!(listed("")?.is_empty());
    let many = |n: usize| (0..n).map(|i| format!("p{i} ")).collect::<String>();
    assert_eq!(listed(&many(64))?.len(), 64);
    assert!(listed(&many(65)).is_err());
    let none = parse_document("<t/>")?;
    assert!(inclusive_prefixes(&Scoped::root(&none))?.is_empty());
    Ok(())
}

// --- its size --------------------------------------------------------------

fn spaces_after(text: &str, len: usize) -> String {
    format!("{text}{}", " ".repeat(len - text.len()))
}

#[test]
fn a_response_is_measured_at_its_limits() -> Done {
    // Spaces after the document, then spaces in its encoding.
    let xml = String::from_utf8(STANDARD.decode(issue(json!({})))?)?;
    let padded = |len: usize| STANDARD.encode(spaces_after(&xml, len));
    verify(&padded(MAX_RESPONSE_BYTES))?;
    for over in [1, 2] {
        refused(verify(&padded(MAX_RESPONSE_BYTES + over)), "too large");
    }
    let spaced = |len: usize| spaces_after(&issue(json!({})), len);
    verify(&spaced(MAX_RESPONSE_BYTES * 2))?;
    for over in [1, 2] {
        refused(verify(&spaced(MAX_RESPONSE_BYTES * 2 + over)), "too large");
    }
    refused(verify(&STANDARD.encode(b"<a>\xff</a>")), "not UTF-8");
    Ok(())
}

#[test]
fn a_response_is_counted_at_its_limits() -> Done {
    let measure = |xml: &str| refuse_oversized(&parse_document(xml)?);
    let elements = |n: usize| format!("<r>{}</r>", "<a/>".repeat(n - 1));
    measure(&elements(MAX_RESPONSE_ELEMENTS))?;
    for over in [1, 2] {
        let err = measure(&elements(MAX_RESPONSE_ELEMENTS + over)).err();
        assert!(err.is_some_and(|e| e.contains("more than 10000 elements")));
    }

    // Three declarations on each of them, and the rest on the root.
    let declarations = |n: usize| {
        let each = "<a xmlns:p=\"u:1\" xmlns:q=\"u:2\" xmlns:r=\"u:3\"/>".repeat(9_999);
        let rest: String = (0..n - 29_997)
            .map(|i| format!(" xmlns:z{i}=\"u:z\""))
            .collect();
        format!("<r{rest}>{each}</r>")
    };
    measure(&declarations(MAX_RESPONSE_NS_DECLS))?;
    for over in [1, 2] {
        let err = measure(&declarations(MAX_RESPONSE_NS_DECLS + over)).err();
        assert!(err.is_some_and(|e| e.contains("more than 30000 namespace declarations")));
    }

    let prefixes = |n: usize| {
        let all: String = (0..n).map(|i| format!(" xmlns:p{i}=\"u:p\"")).collect();
        format!("<r{all}/>")
    };
    measure(&prefixes(MAX_RESPONSE_PREFIXES))?;
    for over in [1, 2] {
        let err = measure(&prefixes(MAX_RESPONSE_PREFIXES + over)).err();
        assert!(err.is_some_and(|e| e.contains("more than 64 namespace prefixes")));
    }
    Ok(())
}

// --- what the caller says --------------------------------------------------

#[test]
fn what_a_response_is_held_to_is_read_by_type() -> Done {
    for (option, why) in [
        (json!({"certificate": null}), "certificates is required"),
        (
            json!({"certificate": 1}),
            "certificate must be a String or an Array",
        ),
        (
            json!({"certificates": [1]}),
            "certificates must hold Strings",
        ),
        (json!({"audience": null}), "expected audience is required"),
        (json!({"audience": ""}), "expected audience is required"),
        (json!({"audience": 1}), "audience must be a String"),
        (json!({"acs_url": null}), "expected acs_url is required"),
        (
            json!({"idp_entity_id": 1}),
            "idp_entity_id must be a String",
        ),
        (json!({"request_id": 1}), "request_id must be a String"),
        (json!({"request_id": ""}), "request_id is required"),
        (
            json!({"allow_sha1": "yes"}),
            "allow_sha1 must be true or false",
        ),
        (json!({"now": "soon"}), "now must be an Int"),
        (json!({"clock_skew": -1}), "between 0 and 600"),
        (json!({"clock_skew": 601}), "between 0 and 600"),
    ] {
        let err = expected(option.clone()).err().ok_or("it was accepted")?;
        assert!(err.contains(why), "{option}: {err}");
    }
    let trust = |more: Json| expected(more).map(|expected| expected.trust);
    assert_eq!(trust(json!({"clock_skew": 600}))?.clock_skew, 600);
    assert_eq!(trust(json!({"clock_skew": 0}))?.clock_skew, 0);
    let plain = trust(json!({"clock_skew": null, "allow_sha1": false}))?;
    assert_eq!(plain.clock_skew, 120);
    assert!(!plain.allow_sha1 && !plain.require_valid_certificate);
    assert!(trust(json!({"allow_sha1": true}))?.allow_sha1);
    // Both keys of the hash are read.
    assert_eq!(trust(json!({"certificates": IDP_CERT}))?.keys.len(), 2);
    Ok(())
}

#[test]
fn without_a_clock_of_its_own_a_response_is_held_to_this_one() -> Done {
    let real = || -> Result<i64, Box<dyn std::error::Error>> {
        Ok(std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs() as i64)
    };
    let before = real()?;
    let now = expected(json!({"now": null}))?.trust.now;
    assert!((before..=real()?).contains(&now), "{now}");
    Ok(())
}

// --- the request and the metadata ------------------------------------------

#[test]
fn a_request_says_what_it_was_asked() -> Done {
    let ask = |more: Json| -> Result<Json, String> {
        let mut opts = json!({
            "idp_sso_url": "http://idp.test/sso?a=1&b=2", "acs_url": ACS, "sp_entity_id": "a<b>\"",
        });
        for (key, value) in more.as_object().into_iter().flatten() {
            opts[key] = value.clone();
        }
        auth_request(&opts)
    };
    let said = |made: &Json, key: &str| made[key].as_str().unwrap_or_default().to_string();
    let plain = ask(json!({}))?;
    let xml = said(&plain, "xml");
    assert!(
        xml.contains("Destination=\"http://idp.test/sso?a=1&amp;b=2\""),
        "{xml}"
    );
    assert!(
        xml.contains("<saml:Issuer>a&lt;b&gt;&quot;</saml:Issuer>"),
        "{xml}"
    );
    assert!(
        !xml.contains("ForceAuthn") && !xml.contains("NameIDPolicy"),
        "{xml}"
    );
    assert!(!said(&plain, "url").contains("RelayState"));
    let issued = xml.split("IssueInstant=\"").nth(1).unwrap_or_default();
    let issued = parse_instant(issued.split('"').next().unwrap_or_default(), "x")?;
    assert!((unix_now() - issued).abs() < 60, "{issued}");

    let named = said(&ask(json!({"name_id_format": "urn:f"}))?, "xml");
    assert!(named.contains("<samlp:NameIDPolicy Format=\"urn:f\" AllowCreate=\"true\"/>"));
    let bare = ask(json!({"idp_sso_url": "https://idp.test/sso"}))?;
    assert!(said(&bare, "url").starts_with("https://idp.test/sso?SAMLRequest="));

    assert!(ask(json!({"relay_state": "r".repeat(80)})).is_ok());
    let long = ask(json!({"relay_state": "r".repeat(81)})).err();
    assert!(long.is_some_and(|e| e.contains("longer than the 80 bytes")));
    for (option, why) in [
        (
            json!({"acs_url": "ftp://x"}),
            "acs_url must be an http(s) URL",
        ),
        (json!({"sp_entity_id": null}), "sp_entity_id is required"),
        (
            json!({"force_authn": 1}),
            "force_authn must be true or false",
        ),
    ] {
        let err = ask(option).err().ok_or("it was accepted")?;
        assert!(err.contains(why), "{err}");
    }
    assert_eq!(instant(0), "1970-01-01T00:00:00Z");
    assert_eq!(parse_instant(" 1970-01-01T01:00:00+01:00 ", "x")?, 0);
    assert_eq!(
        parse_instant("soon", "x").err().as_deref(),
        Some("x is not a timestamp: soon")
    );
    Ok(())
}

/// An identity provider's metadata, around its signing certificate.
fn provider(edit: impl Fn(String) -> String) -> String {
    let certificate: String = IDP_CERT.lines().filter(|l| !l.contains("-----")).collect();
    edit(format!(
        "<md:EntityDescriptor xmlns:md=\"{MD_NS}\" xmlns:ds=\"{DSIG_NS}\" entityID=\"{IDP}\">\
         <md:IDPSSODescriptor><md:KeyDescriptor><ds:KeyInfo><ds:X509Data>\
         <ds:X509Certificate>{certificate}</ds:X509Certificate></ds:X509Data></ds:KeyInfo>\
         </md:KeyDescriptor>\
         <md:SingleSignOnService Binding=\"{BINDING_REDIRECT}\" Location=\"https://idp.test/1\"/>\
         <md:SingleSignOnService Binding=\"{BINDING_REDIRECT}\" Location=\"https://idp.test/2\"/>\
         </md:IDPSSODescriptor></md:EntityDescriptor>"
    ))
}

#[test]
fn metadata_names_one_provider_with_what_it_takes() -> Done {
    // A key without a use signs too, and the first address is the one.
    let read = parse_metadata(&provider(|xml| xml))?;
    assert_eq!(read["sso_url"], json!("https://idp.test/1"));
    assert_eq!(read["certificates"].as_array().map(Vec::len), Some(1));

    for (xml, why) in [
        (
            provider(|xml| format!("<md:EntitiesDescriptor xmlns:md=\"{MD_NS}\">{xml}{xml}</md:EntitiesDescriptor>")),
            "describes 2 identity providers",
        ),
        (
            provider(|xml| format!("<md:Other xmlns:md=\"{MD_NS}\">{xml}</md:Other>")),
            "describes no identity provider",
        ),
        (
            provider(|xml| xml.replace(" entityID=", " other=")),
            "the EntityDescriptor has no entityID",
        ),
        (
            provider(|xml| xml.replace(BINDING_REDIRECT, BINDING_POST)),
            "offers no HTTP-Redirect single sign-on service (found: urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST, urn",
        ),
        (
            provider(|xml| xml.replace("<md:KeyDescriptor>", "<md:KeyDescriptor use=\"encryption\">")),
            "publishes no signing certificate",
        ),
        (
            provider(|xml| xml.replace("<ds:X509Certificate>", "<ds:X509Certificate>!")),
            "X509Certificate is not valid base64",
        ),
        ("<".to_string(), "the metadata is not XML"),
    ] {
        let err = parse_metadata(&xml).err().ok_or("it was accepted")?;
        assert!(err.contains(why), "{err}");
    }

    let padded = |len: usize| spaces_after(&provider(|xml| xml), len);
    assert!(parse_metadata(&padded(MAX_RESPONSE_BYTES)).is_ok());
    for over in [1, 2] {
        let err = parse_metadata(&padded(MAX_RESPONSE_BYTES + over)).err();
        assert!(err.is_some_and(|e| e.contains("too large")));
    }

    let ours = metadata(&json!({"sp_entity_id": SP, "acs_url": ACS, "name_id_format": "urn:f"}))?;
    let ours = ours.as_str().unwrap_or_default();
    assert!(ours.contains("<md:NameIDFormat>urn:f<"));
    // Neither is offered unless it was asked for.
    assert!(!ours.contains("KeyDescriptor") && !ours.contains("SingleLogoutService"));
    Ok(())
}

#[test]
fn metadata_says_where_a_logout_goes() -> Done {
    let read = parse_metadata(&provider(|xml| xml))?;
    assert_eq!(read["slo_url"], json!(null));
    assert_eq!(read["slo_response_url"], json!(null));

    let with = |services: &str| {
        parse_metadata(&provider(|xml| {
            xml.replacen(
                "<md:SingleSignOnService",
                &format!("{services}<md:SingleSignOnService"),
                1,
            )
        }))
    };
    let service = |binding: &str, more: &str| {
        format!("<md:SingleLogoutService Binding=\"{binding}\" {more}/>")
    };
    let posted = service(BINDING_POST, "Location=\"https://idp.test/post\"");
    assert_eq!(with(&posted)?["slo_url"], json!(null));
    let redirected = service(BINDING_REDIRECT, "Location=\"https://idp.test/out\"");
    let read = with(&format!("{posted}{redirected}"))?;
    assert_eq!(read["slo_url"], json!("https://idp.test/out"));
    assert_eq!(read["slo_response_url"], json!("https://idp.test/out"));
    let split = service(
        BINDING_REDIRECT,
        "Location=\"https://idp.test/out\" ResponseLocation=\"https://idp.test/done\"",
    );
    let read = with(&split)?;
    assert_eq!(read["slo_url"], json!("https://idp.test/out"));
    assert_eq!(read["slo_response_url"], json!("https://idp.test/done"));

    let slo = "https://app.test/saml/slo?a=1&b=2";
    let ours = metadata(&json!({"sp_entity_id": SP, "acs_url": ACS, "slo_url": slo}))?;
    let ours = ours.as_str().unwrap_or_default();
    let document = parse_document(ours)?;
    let descriptor = Scoped::root(&document).only(MD_NS, "SPSSODescriptor")?;
    let offered: Vec<_> = descriptor
        .named(MD_NS, "SingleLogoutService")
        .iter()
        .map(|service| (service.attr("Binding"), service.attr("Location")))
        .collect();
    assert_eq!(
        offered,
        [
            (Some(BINDING_REDIRECT), Some(slo)),
            (Some(BINDING_POST), Some(slo))
        ]
    );
    let bad = json!({"sp_entity_id": SP, "acs_url": ACS, "slo_url": "/saml/slo"});
    refused(metadata(&bad), "slo_url must be an http(s) URL");
    Ok(())
}

// --- the class, and the responses of specs ----------------------------------

fn call(method: &str, args: &[Json]) -> Result<Json, String> {
    let mut env = Environment::new();
    register_saml_builtins(&mut env);
    let Some(Value::Class(class)) = env.get("Saml") else {
        return Err("Saml is not a class".to_string());
    };
    assert_eq!(class.name, "Saml");
    let native = class.native_static_methods.get(method).cloned();
    let args: Vec<Value> = args
        .iter()
        .map(|arg| json_to_value(arg.clone()))
        .collect::<Result<_, _>>()?;
    let native = native.ok_or_else(|| format!("Saml.{method} is missing"))?;
    value_to_json(&(native.func)(&args)?)
}

#[test]
fn the_class_reads_its_arguments() -> Done {
    let held = json!({
        "certificate": IDP_CERT, "audience": SP, "acs_url": ACS,
        "request_id": "_req1", "idp_entity_id": IDP, "now": NOW + 10,
    });
    let verified = call("verify_response", &[json!(issue(json!({}))), held.clone()])?;
    assert_eq!(verified["name_id"], json!("ada@example.com"));
    let read = call("parse_metadata", &[json!(provider(|xml| xml))])?;
    assert_eq!(read["entity_id"], json!(IDP));
    let ours = call("metadata", &[json!({"sp_entity_id": SP, "acs_url": ACS})])?;
    assert!(ours.as_str().is_some_and(|xml| xml.contains(SP)));

    let sent = json!({
        "idp_slo_url": ACS, "sp_entity_id": IDP, "private_key": IDP_KEY, "name_id": "ada",
        "in_response_to": "_req1",
    });
    let mut held_out = held.clone();
    held_out["now"] = json!(unix_now());
    held_out["binding"] = json!("redirect");
    held_out["slo_url"] = json!(ACS);
    for (send, verify, read) in [
        ("logout_request", "verify_logout_request", "name_id"),
        (
            "logout_response",
            "verify_logout_response",
            "in_response_to",
        ),
    ] {
        let message = call(send, std::slice::from_ref(&sent))?;
        let query = message["url"].as_str().and_then(|url| url.split_once('?'));
        let query = query.ok_or("no query")?.1;
        let verified = call(verify, &[json!(query), held_out.clone()])?;
        assert!(verified[read].is_string(), "{verified}");
        let error = call(verify, &[json!(query), held.clone()]).err();
        let why = format!("Saml.{verify}(): binding is required");
        assert_eq!(error, Some(why));
    }

    for (method, args, why) in [
        (
            "auth_request",
            vec![],
            "Saml.auth_request(): options is required",
        ),
        (
            "auth_request",
            vec![json!(1)],
            "Saml.auth_request(): options must be a Hash, got ",
        ),
        (
            "auth_request",
            vec![json!({})],
            "Saml.auth_request(): idp_sso_url is required",
        ),
        (
            "parse_metadata",
            vec![],
            "Saml.parse_metadata(): the metadata is required",
        ),
        (
            "parse_metadata",
            vec![json!(1)],
            "Saml.parse_metadata(): the metadata must be a String, got ",
        ),
        (
            "verify_response",
            vec![json!("x"), json!("y")],
            "Saml.verify_response(): expected must be a Hash, got ",
        ),
        (
            "verify_response",
            vec![json!("!"), held],
            "Saml.verify_response(): the response is not valid base64",
        ),
    ] {
        let err = call(method, &args).err().ok_or("it was accepted")?;
        assert!(err.starts_with(why), "{err}");
    }
    Ok(())
}

#[test]
fn a_response_for_a_spec_says_what_it_was_asked() -> Done {
    let ask = |more: Json| -> Result<Json, String> {
        let mut opts = json!({
            "private_key": IDP_KEY, "issuer": IDP, "acs_url": ACS, "audience": SP,
            "name_id": "ada", "request_id": "_req1",
        });
        for (key, value) in more.as_object().into_iter().flatten() {
            opts[key] = value.clone();
        }
        test_response(&opts)
    };
    let now = unix_now();
    let made = ask(json!({"lifetime": 60, "name_id_format": "urn:f", "attributes": {"a": "1"}}))?;
    let verified = verify_response(
        made.as_str().ok_or("not a string")?,
        &expected(json!({"now": null}))?,
    )?;
    assert_eq!(verified["name_id_format"], json!("urn:f"));
    assert_eq!(verified["attributes"], json!({"a": ["1"]}));
    let left = verified["expires_at"].as_i64().unwrap_or_default() - now;
    assert!((60..120).contains(&left), "{left}");
    assert_ne!(ask(json!({}))?, ask(json!({}))?);

    for (option, why) in [
        (json!({"sign": "nothing"}), "sign must be assertion"),
        (
            json!({"attributes": {"a": 1}}),
            "attributes must hold Strings",
        ),
        (
            json!({"attributes": {"a": [1]}}),
            "attributes must hold Strings",
        ),
        (json!({"name_id": null}), "name_id is required"),
    ] {
        let err = ask(option).err().ok_or("it was accepted")?;
        assert!(err.contains(why), "{err}");
    }
    Ok(())
}
