# CEREBRO — Configuración de Agente y Skills del Proyecto

## Qué es el proyecto
Cerebro empresarial *self-hosted* escrito en **Rust** (`axum`, `rmcp` para MCP, `sqlx` + PostgreSQL 17 con RLS y `pgvector`) junto con el proceso aislado `lector/` (`cerebro-lector`, con `seccomp` en Linux y Job Objects en Windows) para extracción segura de documentos, grafo de entidades, contexto por persona con herencia de permisos (`--solo-ia-local`) y futura interfaz web en Svelte + Sigma.js.

## Skills mínimas activas en este proyecto (`.agents/skills/`)
Decididas con visto bueno del usuario el 2026-12-24 para priorizar presupuesto de contexto y ahorrar tokens:

### Flujo y proceso (`superpowers` + `graphify`)
- `brainstorming`
- `writing-plans`
- `executing-plans`
- `subagent-driven-development`
- `dispatching-parallel-agents`
- `test-driven-development`
- `systematic-debugging`
- `verification-before-completion`
- `requesting-code-review`
- `receiving-code-review`
- `finishing-a-development-branch`
- `graphify`

### MCP y futura capa web (Etapa 1)
- `mcp-app-development`
- `frontend-design`
- `ui-review`
- `webapp-testing`
- `playwright-cli`

## Skills descartadas / no activas para este proyecto
No cargar ni activar en este proyecto skills globales ajenas a su dominio:
- **Marketing, ventas, SEO, copy y anuncios** (`market*`, `ads*`, `seo-audit`, `ai-seo`, `cro`, `copywriting`, `cold-email`, `emails`, `pricing`, `marketing-*`, etc.).
- **Video, audio, reels, animación y Blender/3D** (`pueblo-*`, `blender-*`, `threejs-*`, `hyperframes*`, `remotion*`, `viral-*`, `sound-*`, `audio-*`, etc.).
- **Otros stacks no usados en el repositorio** (`n8n-*`, `nodejs-*`, `opencv`, `computer-vision-opencv`, `matplotlib-best-practices`, `make-font`, `make-logo`, `canvas-design`).
