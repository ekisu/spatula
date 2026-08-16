use zeroize::Zeroize;

pub(crate) struct SecretString(String);

impl SecretString {
    pub(crate) fn new(value: String) -> Self {
        Self(value)
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

pub(crate) struct AuthorizationState(SecretString);

impl AuthorizationState {
    pub(crate) fn new(value: String) -> Self {
        Self(SecretString::new(value))
    }

    pub(crate) fn expose(&self) -> &str {
        self.0.expose()
    }
}

pub(crate) struct PkceVerifier(SecretString);

impl PkceVerifier {
    pub(crate) fn new(value: String) -> Self {
        Self(SecretString::new(value))
    }

    pub(crate) fn expose(&self) -> &str {
        self.0.expose()
    }
}

pub(crate) struct AuthorizationCode(SecretString);

impl AuthorizationCode {
    pub(crate) fn new(value: String) -> Self {
        Self(SecretString::new(value))
    }

    pub(crate) fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}
