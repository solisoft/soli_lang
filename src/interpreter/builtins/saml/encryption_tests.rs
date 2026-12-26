//! Encrypted assertions: what an identity provider sends, what a stranger
//! who has the certificate can send, and what each is refused with.

use super::super::tests::*;
use super::*;

type Done = Result<(), Box<dyn std::error::Error>>;

const OTHER_KEY: &str = include_str!("../../../../tests/fixtures/saml/other.key");

/// The same assertion, signed then encrypted by xmlsec1.
const XMLSEC: [&str; 6] = [
    include_str!("../../../../tests/fixtures/saml/xmlsec_aes256-cbc_mgf1p-sha1.xml"),
    include_str!("../../../../tests/fixtures/saml/xmlsec_aes192-cbc_mgf1p.xml"),
    include_str!("../../../../tests/fixtures/saml/xmlsec_aes128-cbc_mgf1p-sha256.xml"),
    include_str!("../../../../tests/fixtures/saml/xmlsec_aes256-gcm_oaep-sha256.xml"),
    include_str!("../../../../tests/fixtures/saml/xmlsec_aes192-gcm_oaep-sha384.xml"),
    include_str!("../../../../tests/fixtures/saml/xmlsec_aes128-gcm_oaep-sha512.xml"),
];

/// `response`, read by a service provider that holds `SP_KEY`.
fn read(response: &str) -> Result<Json, String> {
    super::super::verify_response(response, &expected(json!({ "private_key": SP_KEY }))?)
}

fn read_xml(xml: &str) -> Result<Json, String> {
    read(&STANDARD.encode(xml))
}

fn encrypted(overrides: Json) -> String {
    let mut opts = json!({ "encryption_certificate": SP_CERT });
    for (key, value) in overrides.as_object().into_iter().flatten() {
        opts[key] = value.clone();
    }
    issue(opts)
}

fn xml_of(response: &str) -> Result<String, Box<dyn std::error::Error>> {
    Ok(String::from_utf8(STANDARD.decode(response)?)?)
}

/// An unsigned response whose assertion is `sealed`, as it stands.
fn around(sealed: &str) -> String {
    let xml = unsigned_xml();
    let start = xml.find("<saml:Assertion ").unwrap_or_default();
    let end = xml.find("</samlp:Response>").unwrap_or_default();
    format!(
        "{}<saml:EncryptedAssertion>{sealed}</saml:EncryptedAssertion>{}",
        &xml[..start],
        &xml[end..]
    )
}

/// The signed assertion of a plain response, on its own.
fn signed_assertion() -> Result<String, Box<dyn std::error::Error>> {
    let xml = xml_of(&issue(json!({})))?;
    let start = xml.find("<saml:Assertion ").ok_or("no assertion")?;
    let end = xml.find("</samlp:Response>").ok_or("no end")?;
    Ok(xml[start..end].to_string())
}

const UNREADABLE: &str = "the <EncryptedAssertion> cannot be read with the given private key";

#[test]
fn what_xmlsec_encrypts_is_read() -> Done {
    for xml in XMLSEC {
        let verified = read_xml(xml)?;
        assert_eq!(verified["name_id"], json!("ada-0815"));
        assert_eq!(verified["attributes"]["name"], json!(["Ada Lovelace é"]));
        assert_eq!(verified["session_index"], json!("_s1"));
        assert_eq!(verified["signed"], json!("assertion"));
        assert_eq!(verified["encrypted"], json!(true));

        // What is inside is signed: the same message under another key, or
        // for another provider, is refused as a plain one is.
        let other = expected(json!({"private_key": OTHER_KEY}))?;
        refused(
            super::super::verify_response(&STANDARD.encode(xml), &other),
            UNREADABLE,
        );
        let other = expected(json!({"private_key": SP_KEY, "audience": "urn:other"}))?;
        refused(
            super::super::verify_response(&STANDARD.encode(xml), &other),
            "another audience",
        );
    }
    Ok(())
}

#[test]
fn what_a_spec_seals_is_read_under_every_cipher() -> Done {
    for sign in ["assertion", "response", "both"] {
        for (name, uri, _) in CIPHERS {
            let response = encrypted(json!({"sign": sign, "encryption": name}));
            assert!(xml_of(&response)?.contains(uri), "{name}");
            let verified = read(&response)?;
            assert_eq!(verified["name_id"], json!("ada@example.com"));
            assert_eq!(verified["attributes"]["groups"], json!(["admin", "staff"]));
            assert_eq!(verified["signed"], json!(sign));
            assert_eq!(verified["encrypted"], json!(true));
        }
    }
    assert_eq!(read(&issue(json!({})))?["encrypted"], json!(false));
    // Unnamed, the first: the strongest that authenticates.
    assert!(xml_of(&encrypted(json!({})))?.contains(CIPHERS[0].1));
    // Nothing of the assertion is left in the clear.
    let sealed = xml_of(&encrypted(json!({"sign": "both"})))?;
    assert!(!sealed.contains("ada@example.com") && !sealed.contains("<saml:Assertion"));

    let opts = json!({
        "private_key": IDP_KEY, "issuer": IDP, "acs_url": ACS, "audience": SP,
        "name_id": "ada", "encryption_certificate": SP_CERT, "encryption": "des",
    });
    refused(
        test_response(&opts),
        "encryption must be one of aes256-gcm, aes192-gcm, aes128-gcm, aes256-cbc",
    );
    Ok(())
}

#[test]
fn encryption_is_no_signature() -> Done {
    refused(
        read(&encrypted(json!({"sign": "none"}))),
        "neither the response nor the assertion is signed",
    );
    // Signed by a stranger, then sealed with the certificate anyone has.
    refused(
        read(&encrypted(json!({"private_key": OTHER_KEY}))),
        "the signature on the <Assertion> does not verify",
    );
    // An assertion of ours, edited and sealed again.
    let edited = signed_assertion()?.replacen("ada@", "eve@", 1);
    let xml = around(&seal(&edited, SP_CERT, None)?);
    refused(read_xml(&xml), "was modified after it was signed");
    let genuine = around(&seal(&signed_assertion()?, SP_CERT, None)?);
    assert_eq!(read_xml(&genuine)?["name_id"], json!("ada@example.com"));
    Ok(())
}

#[test]
fn a_signed_response_is_checked_before_anything_is_decrypted() -> Done {
    let response = xml_of(&encrypted(json!({"sign": "response"})))?;
    let edited = response.replacen("<xenc:CipherValue>", "<xenc:CipherValue>AAAA", 2);
    refused(
        read_xml(&edited),
        "the <Response> was modified after it was signed",
    );
    Ok(())
}

#[test]
fn a_key_is_asked_for_by_name() -> Done {
    let without = expected(json!({}))?;
    let response = encrypted(json!({}));
    refused(
        super::super::verify_response(&response, &without),
        "the <EncryptedAssertion> is encrypted and no private_key was given",
    );
    // A blank one is a setting nobody filled in.
    let blank = expected(json!({"private_key": " ", "private_keys": ["", "\n"]}))?;
    assert!(blank.private_keys.is_empty());

    // The key in use and the one it replaces.
    for keys in [json!([OTHER_KEY, SP_KEY]), json!([SP_KEY, OTHER_KEY])] {
        let both = expected(json!({ "private_keys": keys }))?;
        assert!(super::super::verify_response(&response, &both).is_ok());
    }
    let four = vec![OTHER_KEY; 4];
    assert_eq!(
        expected(json!({ "private_keys": four }))?
            .private_keys
            .len(),
        4
    );
    let five = vec![OTHER_KEY; 5];
    let error = expected(json!({ "private_keys": five })).err();
    assert_eq!(
        error,
        Some("private_keys holds more than 4 keys".to_string())
    );
    let error = expected(json!({ "private_key": "x" })).err();
    assert!(error.is_some_and(|e| e.starts_with("private_key: ")));
    Ok(())
}

#[test]
fn every_unreadable_content_is_the_same_refusal() -> Done {
    let assertion = signed_assertion()?;
    for cipher in ["aes256-gcm", "aes128-cbc"] {
        for content in [
            "",
            "text",
            "<saml:Assertion",
            "<unbound:Assertion",
            &format!("text{assertion}"),
            &format!("{assertion}{assertion}"),
            // Closing the root this is read in, and opening another.
            &format!("</opened>{assertion}<opened>"),
            &format!("{assertion}</opened><opened>"),
            "<!DOCTYPE a [<!ENTITY x \"y\">]><a>&x;</a>",
        ] {
            let xml = around(&seal(content, SP_CERT, Some(cipher))?);
            assert_eq!(
                read_xml(&xml).err().as_deref(),
                Some(UNREADABLE),
                "{content}"
            );
        }
    }
    let sealed = around(&seal(&assertion, SP_CERT, None)?);
    let ends: Vec<usize> = sealed
        .match_indices("</xenc:CipherValue>")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(ends.len(), 2);
    for at in ends {
        // The last octets of the wrapped key, then of the content.
        let mut edited = sealed.clone();
        edited.replace_range(at - 8..at - 4, "AAAA");
        assert_eq!(read_xml(&edited).err().as_deref(), Some(UNREADABLE));
    }
    // Blanks around the element are not content.
    let spaced = around(&seal(&format!("\n {assertion}\n"), SP_CERT, None)?);
    assert!(read_xml(&spaced).is_ok());
    Ok(())
}

#[test]
fn a_sealed_element_must_be_an_assertion_like_any_other() -> Done {
    let not_one = around(&seal("<saml:Other/>", SP_CERT, None)?);
    refused(read_xml(&not_one), "has no <Assertion>");
    let unbound = around(&seal("<foo:Assertion/>", SP_CERT, None)?);
    refused(read_xml(&unbound), "prefix 'foo' is used without");
    // An id of the envelope, used again inside.
    let again = around(&seal("<saml:Assertion ID=\"_r1\"/>", SP_CERT, None)?);
    refused(read_xml(&again), "the id '_r1' appears more than once");
    let many = format!("<saml:Assertion>{}</saml:Assertion>", "<a/>".repeat(10_000));
    let many = around(&seal(&many, SP_CERT, None)?);
    refused(read_xml(&many), "more than 10000 elements");
    Ok(())
}

#[test]
fn one_assertion_is_read_sealed_or_not() -> Done {
    let why = "the response carries more than one assertion";
    let sealed = around(&seal(&signed_assertion()?, SP_CERT, None)?);
    let start = sealed.find("<saml:EncryptedAssertion>").ok_or("no start")?;
    let end = sealed.find("</samlp:Response>").ok_or("no end")?;
    let one = &sealed[start..end];
    let twice = sealed.replacen(one, &format!("{one}{one}"), 1);
    refused(read_xml(&twice), why);
    let beside = sealed.replacen(one, &format!("{one}{}", signed_assertion()?), 1);
    refused(read_xml(&beside), why);
    Ok(())
}

/// A genuine sealed assertion, with its XML edited.
fn with(from: &str, to: &str) -> Result<Json, String> {
    let assertion = signed_assertion().map_err(|e| e.to_string())?;
    let sealed = around(&seal(&assertion, SP_CERT, None)?);
    let edited = sealed.replacen(from, to, 1);
    assert_ne!(edited, sealed, "nothing was edited");
    read_xml(&edited)
}

#[test]
fn what_cannot_be_opened_safely_is_refused_by_name() {
    refused(
        with(OAEP_MGF1P, RSA_1_5),
        "RSA PKCS#1 v1.5, which gives the message away",
    );
    refused(with(OAEP_MGF1P, "urn:t"), "unsupported key transport urn:t");
    refused(
        with(CIPHERS[0].1, "urn:c"),
        "unsupported content encryption urn:c",
    );
    refused(
        with(TYPE_ELEMENT, "http://www.w3.org/2001/04/xmlenc#Content"),
        "does not hold an element but http://www.w3.org/2001/04/xmlenc#Content",
    );
    // A type is optional.
    assert!(with(&format!(" Type=\"{TYPE_ELEMENT}\""), "").is_ok());
    let method = format!("<xenc:EncryptionMethod Algorithm=\"{OAEP_MGF1P}\"/>");
    for (inside, why) in [
        (
            "<ds:DigestMethod Algorithm=\"urn:d\"/>",
            "unsupported key transport digest urn:d",
        ),
        ("<ds:DigestMethod/>", "<DigestMethod> has no Algorithm"),
        (
            "<xenc:OAEPparams>!</xenc:OAEPparams>",
            "OAEPparams is not valid base64",
        ),
        // The key was sealed under SHA-1 and no label.
        (
            "<ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/>",
            UNREADABLE,
        ),
        ("<xenc:OAEPparams>AAAA</xenc:OAEPparams>", UNREADABLE),
    ] {
        let told = format!(
            "<xenc:EncryptionMethod Algorithm=\"{OAEP_MGF1P}\">{inside}</xenc:EncryptionMethod>"
        );
        refused(with(&method, &told), why);
    }
    let mask = |uri: &str| {
        format!(
            "<xenc:EncryptionMethod Algorithm=\"{OAEP}\"><x:MGF xmlns:x=\"{XENC11_NS}\" \
             Algorithm=\"{uri}\"/></xenc:EncryptionMethod>"
        )
    };
    refused(
        with(&method, &mask("urn:m")),
        "unsupported key transport mask urn:m",
    );
    refused(
        with(&method, &mask(&format!("{XENC11_NS}mgf1sha256"))),
        UNREADABLE,
    );
    assert!(with(&method, &mask(&format!("{XENC11_NS}mgf1sha1"))).is_ok());
    // SHA-1 is the mask when a 1.1 message names none.
    let bare = format!("<xenc:EncryptionMethod Algorithm=\"{OAEP}\"/>");
    assert!(with(&method, &bare).is_ok());
}

#[test]
fn a_reference_to_fetch_is_not_followed() -> Done {
    let sealed = around(&seal(&signed_assertion()?, SP_CERT, None)?);
    let start = sealed.rfind("<xenc:CipherValue>").ok_or("no value")?;
    let end = sealed.rfind("</xenc:CipherData>").ok_or("no end")?;
    let mut edited = sealed.clone();
    edited.replace_range(
        start..end,
        "<xenc:CipherReference URI=\"https://x.test/\"/>",
    );
    refused(read_xml(&edited), "<CipherData> has no <CipherValue>");
    Ok(())
}

#[test]
fn the_key_is_found_in_the_data_or_beside_it() -> Done {
    let sealed = around(&seal(&signed_assertion()?, SP_CERT, None)?);
    let start = sealed.find("<xenc:EncryptedKey>").ok_or("no key")?;
    let end = sealed.find("</ds:KeyInfo>").ok_or("no end")?;
    let key = sealed[start..end].to_string();
    let bound = key.replacen(
        "<xenc:EncryptedKey>",
        &format!("<xenc:EncryptedKey xmlns:xenc=\"{XENC_NS}\">"),
        1,
    );
    let place = |inside: usize, beside: usize| {
        sealed.replacen(&key, &key.repeat(inside), 1).replacen(
            "</saml:EncryptedAssertion>",
            &format!("{}</saml:EncryptedAssertion>", bound.repeat(beside)),
            1,
        )
    };
    for (inside, beside) in [(0, 1), (1, 1), (4, 0), (2, 2)] {
        assert!(
            read_xml(&place(inside, beside)).is_ok(),
            "{inside} {beside}"
        );
    }
    let without = sealed.replacen(&key, "", 1).replacen(
        &format!("<ds:KeyInfo xmlns:ds=\"{DSIG_NS}\"></ds:KeyInfo>"),
        "",
        1,
    );
    assert!(!without.contains("KeyInfo"));
    refused(read_xml(&without), "carries 0 encrypted keys; 1 to 4");
    refused(read_xml(&place(0, 0)), "carries 0 encrypted keys; 1 to 4");
    refused(read_xml(&place(3, 2)), "carries 5 encrypted keys; 1 to 4");

    // One recipient among several: the key that is ours is found.
    let other = seal("<a/>", IDP_CERT, None)?;
    let from = other.find("<xenc:EncryptedKey>").ok_or("no key")?;
    let to = other.find("</ds:KeyInfo>").ok_or("no end")?;
    let both = sealed.replacen(&key, &format!("{}{key}", &other[from..to]), 1);
    assert!(read_xml(&both).is_ok());
    Ok(())
}

#[test]
fn an_assertion_counts_on_what_was_declared_above_it() -> Done {
    // The default namespace, and prefixes, of the element it stood in.
    let assertion = "<Assertion/>";
    let xml = around(&seal(assertion, SP_CERT, None)?).replacen(
        "<saml:EncryptedAssertion>",
        &format!("<saml:EncryptedAssertion xmlns=\"{SAML_NS}\" xmlns:q=\"urn:a&amp;b\">"),
        1,
    );
    // Found, in SAML's namespace: refused for what it lacks.
    refused(read_xml(&xml), "the assertion is not SAML 2.0");

    // Written as XML has it, and `xml`, which needs no declaration, left out.
    let above = parse_document("<a xmlns=\"urn:d\" xmlns:q=\"urn:a&amp;b\"><b/></a>")?;
    let place = Scoped::root(&above).children().pop().ok_or("no child")?;
    assert_eq!(
        in_scope_of(&place, "text"),
        "<opened xmlns=\"urn:d\" xmlns:q=\"urn:a&amp;b\">text</opened>"
    );
    Ok(())
}

/// A response whose subject is `subject`, signed on its assertion.
fn with_subject(edit: impl Fn(&str) -> String) -> Result<String, Box<dyn std::error::Error>> {
    let xml = unsigned_xml();
    let start = xml.find("<saml:NameID ").ok_or("no NameID")?;
    let end = xml.find("<saml:SubjectConfirmation ").ok_or("no end")?;
    let name_id = xml[start..end].to_string();
    Ok(sign_assertion(&xml.replacen(&name_id, &edit(&name_id), 1)))
}

fn sealed_id(name_id: &str) -> String {
    let sealed = seal(name_id, SP_CERT, None).unwrap_or_default();
    format!("<saml:EncryptedID>{sealed}</saml:EncryptedID>")
}

#[test]
fn an_encrypted_name_id_is_read_like_a_plain_one() -> Done {
    let verified = read(&with_subject(sealed_id)?)?;
    assert_eq!(verified["name_id"], json!("ada@example.com"));
    assert_eq!(verified["name_id_format"], json!(NAMEID_EMAIL));
    // The assertion itself was not encrypted.
    assert_eq!(verified["encrypted"], json!(false));

    let both = with_subject(|id| format!("{id}{}", sealed_id(id)))?;
    refused(read(&both), "the <Subject> names more than one subject");
    let twice = with_subject(|id| format!("{0}{0}", sealed_id(id)))?;
    refused(read(&twice), "the <Subject> names more than one subject");
    let other = with_subject(|_| sealed_id("<saml:Other/>"))?;
    refused(read(&other), "has no <NameID>");
    let keyless = with_subject(sealed_id)?;
    refused(
        super::super::verify_response(&keyless, &expected(json!({}))?),
        "the <EncryptedID> is encrypted and no private_key was given",
    );
    Ok(())
}

#[test]
fn the_metadata_says_what_is_opened() -> Done {
    let ours = metadata(&json!({"sp_entity_id": SP, "acs_url": ACS, "certificate": SP_CERT}))?;
    let ours = ours.as_str().ok_or("not a string")?;
    let document = parse_document(ours)?;
    let descriptor = Scoped::root(&document).only(MD_NS, "SPSSODescriptor")?;
    let keys = descriptor.named(MD_NS, "KeyDescriptor");
    let uses: Vec<_> = keys.iter().map(|key| key.attr("use")).collect();
    assert_eq!(uses, [Some("signing"), Some("encryption")]);
    let der: String = SP_CERT.lines().filter(|l| !l.contains("-----")).collect();
    for key in &keys {
        let certificate = key
            .only(DSIG_NS, "KeyInfo")?
            .only(DSIG_NS, "X509Data")?
            .only(DSIG_NS, "X509Certificate")?;
        assert_eq!(certificate.text(), der);
    }
    assert!(keys[0].first(MD_NS, "EncryptionMethod").is_none());
    let methods: Vec<_> = keys[1]
        .named(MD_NS, "EncryptionMethod")
        .iter()
        .filter_map(|method| method.attr("Algorithm"))
        .collect();
    assert_eq!(methods.len(), 8);
    assert_eq!(methods[0], CIPHERS[0].1);
    assert!(methods.contains(&OAEP_MGF1P) && methods.contains(&OAEP));
    assert!(!methods.contains(&RSA_1_5));
    // In the order the schema wants: keys, logout, formats, consumer.
    let first = descriptor.children().first().map(|el| el.el.local.clone());
    assert_eq!(first.as_deref(), Some("KeyDescriptor"));

    let weak = include_str!("../../../../tests/fixtures/saml/weak.crt");
    let error = metadata(&json!({"sp_entity_id": SP, "acs_url": ACS, "certificate": weak}));
    refused(error, "RSA key is 1024 bits");
    Ok(())
}
