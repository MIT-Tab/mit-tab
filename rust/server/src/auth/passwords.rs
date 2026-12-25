use std::num::NonZeroU32;

use aws_lc_rs::{
    pbkdf2::{self, PBKDF2_HMAC_SHA256},
    rand::{SecureRandom, SystemRandom},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};

const ITERATIONS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();

pub fn random_secret() -> Result<String, &'static str> {
    let mut bytes = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Could not generate credentials")?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn encode(password: &[u8]) -> Result<String, &'static str> {
    let salt = random_secret()?;
    let mut bytes = [0_u8; 32];
    pbkdf2::derive(
        PBKDF2_HMAC_SHA256,
        ITERATIONS,
        salt.as_bytes(),
        password,
        &mut bytes,
    );
    Ok(format!(
        "pbkdf2_sha256${ITERATIONS}${salt}${}",
        STANDARD.encode(bytes)
    ))
}

pub fn verify(password: &[u8], encoded: &str) -> bool {
    let mut fields = encoded.split('$');
    let (Some(algorithm), Some(iterations), Some(salt), Some(tag), None) = (
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
        fields.next(),
    ) else {
        return false;
    };
    let algorithm = match algorithm {
        "pbkdf2_sha256" => PBKDF2_HMAC_SHA256,
        "pbkdf2_sha1" => pbkdf2::PBKDF2_HMAC_SHA1,
        _ => return false,
    };
    let (Ok(iterations), Ok(tag)) = (iterations.parse::<NonZeroU32>(), STANDARD.decode(tag)) else {
        return false;
    };
    pbkdf2::verify(algorithm, iterations, salt.as_bytes(), password, &tag).is_ok()
}

pub fn dummy_verify(password: &[u8]) {
    let mut scratch = [0_u8; 32];
    pbkdf2::derive(
        PBKDF2_HMAC_SHA256,
        ITERATIONS,
        b"mittab-login",
        password,
        &mut scratch,
    );
}

#[cfg(test)]
mod tests {
    use super::{encode, random_secret, verify};

    #[test]
    fn only_the_right_password_opens_an_account() {
        let password = random_secret().unwrap();
        let encoded = encode(password.as_bytes()).unwrap();
        assert!(verify(password.as_bytes(), &encoded));
        assert!(!verify(random_secret().unwrap().as_bytes(), &encoded));

        let [algorithm, iterations, salt, tag] = encoded.split('$').collect::<Vec<_>>()[..] else {
            panic!("{encoded}");
        };
        for unusable in [
            String::new(),
            // Django stores this for an invited account that has no password yet.
            "!Yk3v0Zb8mQ2sTn5pXc7wRd9fHj1gLa4eUi6oKs0B".into(),
            format!("md5${iterations}${salt}${tag}"),
            format!("{algorithm}$0${salt}${tag}"),
            format!("{algorithm}$many${salt}${tag}"),
            format!("{algorithm}${iterations}${salt}$not base64"),
            format!("{algorithm}${iterations}${salt}$"),
            format!("{encoded}$extra"),
        ] {
            assert!(!verify(password.as_bytes(), &unusable), "{unusable:?}");
        }
    }
}
