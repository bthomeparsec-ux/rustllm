//! AWS Signature Version 4 signing, implemented per the AWS General
//! Reference and verified against the official SigV4 test suite vectors
//! (get-vanilla, post-vanilla, get-vanilla-query-order-key-case, get-utf8).

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

pub const EMPTY_PAYLOAD_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[derive(Debug, Clone)]
pub struct SigV4Credentials {
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
    pub region: String,
    pub service: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SignedRequest {
    pub authorization: String,
    pub x_amz_date: String,
    pub signed_headers: String,
    pub payload_hash: String,
    /// URI-encoded canonical path; use this in the actual request URL so the
    /// signature and the sent path match.
    pub canonical_path: String,
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex(&h.finalize())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(data);
    let out = mac.finalize().into_bytes();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

fn hex(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len() * 2);
    for b in data {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// AWS UriEncode: encode every byte except unreserved chars
/// A-Z a-z 0-9 '-' '.' '_' '~'. Space -> %20.
pub fn uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*b as char)
            }
            b'/' if !encode_slash => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Compute the SigV4 Authorization header for an HTTP request.
///
/// - `datetime`: ISO 8601 basic, e.g. `20150830T123600Z`
/// - `query`: raw (key, value) pairs; they are UriEncoded and sorted per spec
/// - `extra_headers`: additional headers to sign beyond host/x-amz-date,
///   e.g. `("content-type", "application/json")`. Must be lowercase names.
pub fn sign(
    creds: &SigV4Credentials,
    method: &str,
    host: &str,
    path: &str,
    query: &[(String, String)],
    extra_headers: &[(&str, String)],
    payload: &[u8],
    datetime: &str,
) -> SignedRequest {
    let canonical_query = canonical_query(query);
    let payload_hash = if payload.is_empty() {
        EMPTY_PAYLOAD_SHA256.to_string()
    } else {
        sha256_hex(payload)
    };

    // Canonical headers: host, x-amz-date, [x-amz-security-token], extras.
    let mut headers: Vec<(String, String)> = vec![
        ("host".into(), host.to_string()),
        ("x-amz-date".into(), datetime.to_string()),
    ];
    if let Some(token) = &creds.session_token {
        headers.push(("x-amz-security-token".into(), token.clone()));
    }
    for (name, value) in extra_headers {
        headers.push((name.to_lowercase(), value.trim().to_string()));
    }
    headers.sort_by(|a, b| a.0.cmp(&b.0));
    let canonical_headers: String = headers
        .iter()
        .map(|(k, v)| format!("{k}:{v}\n"))
        .collect();
    let signed_headers: String = headers
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");

    let canonical_path = uri_encode(path, false);
    let canonical_request = format!(
        "{method}\n{canonical_path}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let hashed_canonical_request = sha256_hex(canonical_request.as_bytes());

    let date = &datetime[..8];
    let scope = format!("{}/{}/{}/aws4_request", date, creds.region, creds.service);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{datetime}\n{scope}\n{hashed_canonical_request}"
    );

    let k_date = hmac_sha256(format!("AWS4{}", creds.secret_key).as_bytes(), date.as_bytes());
    let k_region = hmac_sha256(&k_date, creds.region.as_bytes());
    let k_service = hmac_sha256(&k_region, creds.service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    SignedRequest {
        authorization: format!(
            "AWS4-HMAC-SHA256 Credential={}, SignedHeaders={}, Signature={}",
            format!("{}/{scope}", creds.access_key),
            signed_headers,
            signature
        ),
        x_amz_date: datetime.to_string(),
        signed_headers,
        payload_hash,
        canonical_path,
    }
}

fn canonical_query(query: &[(String, String)]) -> String {
    if query.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Official AWS SigV4 test suite credentials.
    fn creds() -> SigV4Credentials {
        SigV4Credentials {
            access_key: "AKIDEXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
            region: "us-east-1".into(),
            service: "service".into(),
        }
    }

    const DT: &str = "20150830T123600Z";

    #[test]
    fn official_get_vanilla_vector() {
        let signed = sign(&creds(), "GET", "example.amazonaws.com", "/", &[], &[], b"", DT);
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
        assert_eq!(signed.signed_headers, "host;x-amz-date");
    }

    #[test]
    fn official_post_vanilla_vector() {
        let signed = sign(&creds(), "POST", "example.amazonaws.com", "/", &[], &[], b"", DT);
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5da7c1a2acd57cee7505fc6676e4e544621c30862966e37dddb68e92efbe5d6b"
        );
    }

    #[test]
    fn official_query_order_key_case_vector() {
        let signed = sign(
            &creds(),
            "GET",
            "example.amazonaws.com",
            "/",
            &[
                ("Param2".into(), "value2".into()),
                ("Param1".into(), "value1".into()),
            ],
            &[],
            b"",
            DT,
        );
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
        );
    }

    #[test]
    fn official_get_utf8_vector() {
        let signed = sign(&creds(), "GET", "example.amazonaws.com", "/\u{1234}", &[], &[], b"", DT);
        assert_eq!(
            signed.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=8318018e0b0f223aa2bbf98705b62bb787dc9c0e678f255a891fd03141be5d85"
        );
    }

    #[test]
    fn payload_hash_is_body_sha256() {
        let signed = sign(
            &creds(),
            "POST",
            "example.amazonaws.com",
            "/",
            &[],
            &[("content-type", "application/json".into())],
            b"{\"a\":1}",
            DT,
        );
        assert_eq!(signed.payload_hash, sha256_hex(b"{\"a\":1}"));
        assert_eq!(
            signed.signed_headers,
            "content-type;host;x-amz-date",
            "extras sorted into signed headers"
        );
    }

    #[test]
    fn empty_payload_uses_known_hash() {
        let signed = sign(&creds(), "GET", "example.amazonaws.com", "/", &[], &[], b"", DT);
        assert_eq!(signed.payload_hash, EMPTY_PAYLOAD_SHA256);
    }

    #[test]
    fn session_token_is_signed() {
        let mut c = creds();
        c.session_token = Some("FAKE/TOKEN==".into());
        let signed = sign(&c, "GET", "example.amazonaws.com", "/", &[], &[], b"", DT);
        assert!(signed.signed_headers.contains("x-amz-security-token"));
        assert!(signed.authorization.contains("x-amz-security-token"));
        // and differs from the unsigned-token signature
        let plain = sign(&creds(), "GET", "example.amazonaws.com", "/", &[], &[], b"", DT);
        assert_ne!(signed.authorization, plain.authorization);
    }

    #[test]
    fn canonical_path_is_returned_for_request_url() {
        let signed = sign(&creds(), "POST", "bedrock-runtime.us-east-1.amazonaws.com",
            "/model/anthropic.claude-3-sonnet-20240229-v1:0/converse", &[], &[], b"{}", DT);
        assert_eq!(signed.canonical_path, "/model/anthropic.claude-3-sonnet-20240229-v1%3A0/converse");
    }

    #[test]
    fn uri_encode_rules() {
        assert_eq!(uri_encode("a b", true), "a%20b");
        assert_eq!(uri_encode("a/b", true), "a%2Fb");
        assert_eq!(uri_encode("a/b", false), "a/b");
        assert_eq!(uri_encode("AZaz09-._~", true), "AZaz09-._~");
        assert_eq!(uri_encode("\u{1234}", true), "%E1%88%B4");
    }
}

#[cfg(test)]
mod query_encoding_tests {
    use super::*;

    /// Official AWS SigV4 test suite credentials.
    fn creds() -> SigV4Credentials {
        SigV4Credentials {
            access_key: "AKIDEXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
            region: "us-east-1".into(),
            service: "service".into(),
        }
    }

    const DT: &str = "20150830T123600Z";

    #[test]
    fn canonical_query_encodes_and_sorts() {
        let cq = canonical_query(&[
            ("z".into(), "x/y".into()),
            ("a".into(), "b c".into()),
            ("m".into(), "Ü".into()),
        ]);
        assert_eq!(cq, "a=b%20c&m=%C3%9C&z=x%2Fy", "sorted, space %20, slash encoded in values");
    }

    #[test]
    fn canonical_query_empty_value_and_empty_key() {
        let cq = canonical_query(&[("acl".into(), "".into())]);
        assert_eq!(cq, "acl=");
        let cq = canonical_query(&[]);
        assert_eq!(cq, "");
    }

    #[test]
    fn query_encoded_signature_is_deterministic() {
        let args: Vec<(String, String)> = vec![
            ("b".into(), "2".into()),
            ("a".into(), "1".into()),
        ];
        let s1 = sign(&creds(), "GET", "example.amazonaws.com", "/", &args, &[], b"", DT);
        let s2 = sign(&creds(), "GET", "example.amazonaws.com", "/", &args, &[], b"", DT);
        assert_eq!(s1.authorization, s2.authorization);
        // reordering the input must not change the signature (sorting happens
        // after encoding)
        let mut reordered = args.clone();
        reordered.reverse();
        let s3 = sign(&creds(), "GET", "example.amazonaws.com", "/", &reordered, &[], b"", DT);
        assert_eq!(s1.authorization, s3.authorization);
    }
}
