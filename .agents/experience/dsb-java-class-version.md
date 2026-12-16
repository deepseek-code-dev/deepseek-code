---
name: dsb-java-class-version
description: When dsb times out at startup on macOS and only shows old health pings, check the backend error log for a Java class version mismatch.
---

## Symptom
The first Browser call timed out before binding a task. The displayed output log ended with earlier successful health probes, but the local backend was not listening.

## Cause
The configured JAVA_HOME pointed to an absent JDK. dsb fell back to Java 20 on PATH, which cannot load a backend compiled for Java 21. Only the backend's server-10049.err.log showed UnsupportedClassVersionError (65 versus 64).

## Fix
On macOS, `dsb` now checks `java.specification.version` for candidates from JAVA_HOME, PATH and the Homebrew JDK paths before starting the backend. It skips Java versions below 21. For an older dsb, start the stopped backend with a process-local JAVA_HOME, e.g. `JAVA_HOME=/opt/homebrew/opt/openjdk dsb server start` on this host. Use a detached shell. Do not change global Java settings or restart a working shared backend.

## Verification
Homebrew OpenJDK 27 started the existing backend on loopback. The host Browser tool then bound its task and verified playback, navigation and Chinese search on the local TTS documentation site.

`TestFindJavaDarwin` passed. In a separate cold-start directory and port, the installed dsb skipped a nonexistent JAVA_HOME and Java 20 on PATH, selected Homebrew OpenJDK 27 and reached healthy status. Only the isolated instance shut down on idle.
