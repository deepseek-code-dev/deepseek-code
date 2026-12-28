---
name: remote-agent-long-socket
description: SSH project startup fails with an error opening agent.sock when the remote HOME and build name exceed sun_path.
---

## Symptom

The SSH connection works, but the relay cannot connect and the agent reports `Opening the agent socket: path must be shorter than SUN_LEN`.

## Cause

Both roles passed the full per-build path under the remote user's home directory to the Unix socket API. A filesystem path can be valid yet too long for a Unix socket address.

## Fix

Check `SocketAddr::from_pathname` in the dedicated remote-agent process before starting the runtime. When the address does not fit, enter the private build directory and use the relative socket name for both roles. Keep the lock, socket permissions and build identity unchanged.

## Verification

The old Linux release 884a0f56 failed with a home component of 120 bytes. The fixed CLI handled two successive relays with one agent instance and socket mode 0600. The `tools_cli` test `memory_files::remote_development::two_sources_copy_the_agent_to_a_host_without_dcl_at_the_same_time` now forces a long home even under a short temporary path. All four remote development cases passed with the SSH stand-in.
