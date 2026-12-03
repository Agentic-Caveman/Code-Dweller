# Changelog

## 1.0.2

- Improved local GPU placement, context calibration, model loading and recovery.
- Added a live llama-server monitor in Model Control Center with native prefill and decode timings and console output.
- Added integration of existing local plugin folders without duplicating their files, improved plugin compatibility and MCP startup diagnostics.
- Improved worker lifecycle handling, tool execution and Git repository compatibility.

### Local runtime update

This release introduces an updated CUDA llama.cpp runtime (custom b12815). If you have a local CUDA runtime installed, check for its update in Model Control Center > Integrations > Local Runtime & Engines and install the offered update before loading local models. The runtime has its own updater and is not replaced by the application installer. No runtime update is needed if your installed runtime is current; users who do not use local inference can ignore this recommendation.
