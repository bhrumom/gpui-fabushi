use super::provider_session::RoutedProvider;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InferenceRoute {
    Cursor,
    Routed(RoutedProvider),
}

pub fn resolve_inference_route(provider: RoutedProvider) -> InferenceRoute {
    match provider {
        RoutedProvider::Cursor => InferenceRoute::Cursor,
        provider => InferenceRoute::Routed(provider),
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InferenceUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
}

pub trait InferenceSettings: Send + Sync {
    fn inference_provider(&self) -> RoutedProvider;
    fn record_inference_usage(&self, provider: RoutedProvider, usage: InferenceUsage);
}

pub struct HostInferenceService<S> {
    settings: S,
}

impl<S> HostInferenceService<S>
where
    S: InferenceSettings,
{
    pub fn new(settings: S) -> Self {
        Self { settings }
    }

    pub fn route(&self) -> InferenceRoute {
        resolve_inference_route(self.settings.inference_provider())
    }

    pub fn record_usage(&self, provider: RoutedProvider, usage: InferenceUsage) {
        self.settings.record_inference_usage(provider, usage);
    }
}

