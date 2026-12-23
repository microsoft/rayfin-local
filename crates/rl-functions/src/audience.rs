//! Token requests from declared Functions audiences, not caller-supplied resources.

use rl_tokens::Audience;

/// A context token's binding key and the scope requested from the developer's token source.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TokenRequest {
    pub key: String,
    pub scope: String,
}

impl From<Audience> for TokenRequest {
    fn from(audience: Audience) -> Self {
        Self {
            key: audience.udf_name().into(),
            scope: audience.default_scope().into(),
        }
    }
}

impl TokenRequest {
    /// A resource accepted by the worker's `isValidCustomAudience`, never a scope.
    pub fn custom(resource: &str) -> Option<Self> {
        if resource.is_empty()
            || resource.encode_utf16().count() > 512
            || resource.contains('*')
            || resource
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return None;
        }
        let guid = resource.len() == 36
            && resource.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            });
        if !guid {
            let uri = reqwest::Url::parse(resource).ok()?;
            if !matches!(uri.scheme(), "https" | "api")
                || !uri.username().is_empty()
                || uri.password().is_some()
                || resource.contains(['?', '#'])
                || resource.to_ascii_lowercase().ends_with("/.default")
            {
                return None;
            }
        }
        Some(Self {
            key: resource.into(),
            scope: format!("{}/.default", resource.trim_end_matches('/')),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_resources_resolve_to_one_default_scope() {
        for resource in [
            "https://apihub.azure.com",
            "https://contoso.example/api/",
            "api://contoso-api",
            "499b84ac-1321-427f-aa17-267ca6975798",
        ] {
            let request = TokenRequest::custom(resource).unwrap();
            assert_eq!(request.key, resource);
            assert_eq!(
                request.scope,
                format!("{}/.default", resource.trim_end_matches('/'))
            );
        }
    }

    #[test]
    fn invalid_custom_resources_are_not_token_requests() {
        for resource in [
            "",
            "ADO",
            "http://contoso.example",
            "https://user:password@contoso.example",
            "https://contoso.example?scope=x",
            "https://contoso.example#x",
            "https://*.example",
            "https://contoso.example/.default",
            "api://contoso/.DEFAULT",
            "https://contoso.example/\n",
            "https://",
        ] {
            assert!(TokenRequest::custom(resource).is_none(), "{resource:?}");
        }
        assert!(TokenRequest::custom(&format!("api://{}", "x".repeat(512))).is_none());
    }
}
