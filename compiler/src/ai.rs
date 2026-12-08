use std::fmt;
use std::sync::Arc;

/// Validated request passed from the Mosh runtime to a host-provided AI provider.
#[derive(Debug, Clone, PartialEq)]
pub struct AiGenerationRequest {
    pub prompt: String,
    pub model: Option<String>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f64>,
}

/// Normalized text-generation response returned to Mosh programs.
#[derive(Debug, Clone, PartialEq)]
pub struct AiGenerationResponse {
    pub text: String,
    pub provider: String,
    pub model: String,
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    pub finish_reason: Option<String>,
}

/// Describes the provider currently attached to a runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiCapability {
    pub available: bool,
    pub provider: String,
    pub models: Vec<String>,
    pub supports_embeddings: bool,
}

/// Stable error returned by an AI host adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiError {
    pub code: String,
    pub message: String,
}

impl AiError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new("AI_UNAVAILABLE", message)
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new("AI_INVALID_REQUEST", message)
    }

    pub fn provider_failure(message: impl Into<String>) -> Self {
        Self::new("AI_PROVIDER_FAILURE", message)
    }
}

impl fmt::Display for AiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for AiError {}

/// Host contract for connecting cloud, local, or application-managed AI providers.
///
/// Mosh does not bundle a model or credentials. A native host supplies an adapter
/// and controls provider selection, network access, privacy policy, and secrets.
pub trait AiBackend: Send + Sync {
    fn provider_name(&self) -> &str;
    fn is_available(&self) -> bool;

    fn models(&self) -> Vec<String> {
        Vec::new()
    }

    fn supports_embeddings(&self) -> bool {
        false
    }

    fn generate_text(
        &self,
        request: &AiGenerationRequest,
    ) -> Result<AiGenerationResponse, AiError>;

    fn create_embedding(
        &self,
        _text: &str,
        _model: Option<&str>,
    ) -> Result<Vec<f32>, AiError> {
        Err(AiError::unavailable("the configured AI provider does not support embeddings"))
    }
}

#[derive(Debug, Default)]
pub struct UnsupportedAiBackend;

impl AiBackend for UnsupportedAiBackend {
    fn provider_name(&self) -> &str {
        "none"
    }

    fn is_available(&self) -> bool {
        false
    }

    fn generate_text(
        &self,
        _request: &AiGenerationRequest,
    ) -> Result<AiGenerationResponse, AiError> {
        Err(AiError::unavailable(
            "no AI provider is configured; attach an AiBackend from the native host",
        ))
    }
}

/// Cloneable registry shared by imported Mosh modules.
#[derive(Clone)]
pub struct AiRegistry {
    backend: Arc<dyn AiBackend>,
}

impl fmt::Debug for AiRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AiRegistry")
            .field("provider", &self.backend.provider_name())
            .field("available", &self.backend.is_available())
            .finish()
    }
}

impl Default for AiRegistry {
    fn default() -> Self {
        Self::unsupported()
    }
}

impl AiRegistry {
    pub fn new(backend: Arc<dyn AiBackend>) -> Self {
        Self { backend }
    }

    pub fn unsupported() -> Self {
        Self::new(Arc::new(UnsupportedAiBackend))
    }

    pub fn capability(&self) -> AiCapability {
        AiCapability {
            available: self.backend.is_available(),
            provider: self.backend.provider_name().to_owned(),
            models: self.backend.models(),
            supports_embeddings: self.backend.supports_embeddings(),
        }
    }

    pub fn generate_text(
        &self,
        request: &AiGenerationRequest,
    ) -> Result<AiGenerationResponse, AiError> {
        if request.prompt.trim().is_empty() {
            return Err(AiError::invalid_request("prompt must not be empty"));
        }
        if request.max_tokens.is_some_and(|value| value == 0 || value > 1_000_000) {
            return Err(AiError::invalid_request("max_tokens must be between 1 and 1000000"));
        }
        if request.temperature.is_some_and(|value| !value.is_finite() || !(0.0..=2.0).contains(&value)) {
            return Err(AiError::invalid_request("temperature must be a finite number between 0 and 2"));
        }
        if !self.backend.is_available() {
            return Err(AiError::unavailable("the configured AI provider is not available"));
        }
        let response = self.backend.generate_text(request)?;
        if response.text.len() > 4 * 1024 * 1024 {
            return Err(AiError::provider_failure("AI response exceeds the 4 MiB safety limit"));
        }
        if response.provider.trim().is_empty() || response.model.trim().is_empty() {
            return Err(AiError::provider_failure("AI provider returned an empty provider or model name"));
        }
        Ok(response)
    }

    pub fn create_embedding(
        &self,
        text: &str,
        model: Option<&str>,
    ) -> Result<Vec<f32>, AiError> {
        if text.trim().is_empty() {
            return Err(AiError::invalid_request("embedding text must not be empty"));
        }
        if !self.backend.is_available() || !self.backend.supports_embeddings() {
            return Err(AiError::unavailable("the configured AI provider does not offer embeddings"));
        }
        let values = self.backend.create_embedding(text, model)?;
        if values.is_empty() || values.len() > 1_000_000 || values.iter().any(|value| !value.is_finite()) {
            return Err(AiError::provider_failure("AI provider returned an empty, oversized, or non-finite embedding"));
        }
        Ok(values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestBackend;

    impl AiBackend for TestBackend {
        fn provider_name(&self) -> &str { "test-provider" }
        fn is_available(&self) -> bool { true }
        fn models(&self) -> Vec<String> { vec!["test-model".into()] }
        fn supports_embeddings(&self) -> bool { true }

        fn generate_text(&self, request: &AiGenerationRequest) -> Result<AiGenerationResponse, AiError> {
            Ok(AiGenerationResponse {
                text: format!("generated: {}", request.prompt),
                provider: self.provider_name().into(),
                model: request.model.clone().unwrap_or_else(|| "test-model".into()),
                input_tokens: Some(3),
                output_tokens: Some(4),
                finish_reason: Some("stop".into()),
            })
        }

        fn create_embedding(&self, _text: &str, _model: Option<&str>) -> Result<Vec<f32>, AiError> {
            Ok(vec![0.25, -0.5, 0.75])
        }
    }

    #[test]
    fn unsupported_backend_is_explicit_and_does_not_fake_availability() {
        let registry = AiRegistry::unsupported();
        let capability = registry.capability();
        assert!(!capability.available);
        assert_eq!(capability.provider, "none");
        let request = AiGenerationRequest {
            prompt: "hello".into(), model: None, max_tokens: None, temperature: None,
        };
        assert_eq!(registry.generate_text(&request).unwrap_err().code, "AI_UNAVAILABLE");
    }

    #[test]
    fn host_backend_generates_text_and_embeddings() {
        let registry = AiRegistry::new(Arc::new(TestBackend));
        let request = AiGenerationRequest {
            prompt: "explain ownership".into(),
            model: Some("test-model".into()),
            max_tokens: Some(128),
            temperature: Some(0.2),
        };
        let response = registry.generate_text(&request).unwrap();
        assert_eq!(response.provider, "test-provider");
        assert_eq!(response.text, "generated: explain ownership");
        assert_eq!(registry.create_embedding("mosh", None).unwrap(), vec![0.25, -0.5, 0.75]);
    }

    #[test]
    fn registry_rejects_invalid_generation_and_embedding_inputs() {
        let registry = AiRegistry::new(Arc::new(TestBackend));
        let empty = AiGenerationRequest {
            prompt: "  ".into(), model: None, max_tokens: None, temperature: None,
        };
        assert_eq!(registry.generate_text(&empty).unwrap_err().code, "AI_INVALID_REQUEST");
        let bad_temperature = AiGenerationRequest {
            prompt: "hello".into(), model: None, max_tokens: None, temperature: Some(3.0),
        };
        assert_eq!(registry.generate_text(&bad_temperature).unwrap_err().code, "AI_INVALID_REQUEST");
        assert_eq!(registry.create_embedding(" ", None).unwrap_err().code, "AI_INVALID_REQUEST");
    }
}
