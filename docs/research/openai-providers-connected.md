# OpenAI-Compatible Provider Connections

## Status: ✅ Fully Connected

The embedded catalog already includes all OpenAI-compatible providers. They are ready for use.

## Available Providers

### Fully OpenAI-Compatible
1. **openrouter** (`open-ai-chat`)
   - Base: `https://openrouter.ai/api/v1`
   - Features: Chat, image generation
   - OAuth: `openrouter` flow

2. **kimi-code** (`open-ai-chat`)
   - Base: `https://api.kimi.com/coding/v1`
   - Features: Chat
   - OAuth: `kimi` flow

### OpenAI-Codex Compatible
3. **openai-codex** (`open-ai-codex`)
   - Base: `https://chatgpt.com/backend-api`
   - Features: Chat, image generation
   - OAuth: `openai-codex` flow
   - Specialized for Codex subscription

### OpenAI-Responses Compatible
4. **github-copilot** (`open-ai-responses`)
   - Base: `https://api.githubcopilot.com`
   - Features: Chat
   - OAuth: `github-copilot` flow

### Azure OpenAI
5. **azure** (`open-ai-chat`)
   - Base: `https://{region}.openai.azure.com/openai/deployments/{deployment}`
   - Features: Chat, audio_speech, audio_transcription
   - API Version: `2024-10-21`

## Connection Flow

```
Catalog::embedded()
  → providers.toml (registered providers)
  → builtin.rs (codec bindings)
  → Registry (codec routing)
  → Transport (HTTP/WebSocket)
  → Provider API
```

## Usage

Providers are automatically available through:
- `Catalog::embedded()` - Embedded catalog
- `Registry::builder(catalog)` - Runtime registry
- Direct codec selection in `builtin.rs`

All providers are authenticated via environment variables or OAuth flows defined in providers.toml.
