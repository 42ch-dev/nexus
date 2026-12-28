//! Generic ACP `mcp_servers` and custom-agent descriptor validation probe.
//!
//! The ACP client/transport lives in `agents-hub`; nexus42 owns no direct ACP
//! SDK edge. This probe pins the retained generic descriptor path through
//! `agents-hub`'s public validation surface: a client may attach `Stdio`,
//! `Http` and `Sse` MCP server descriptors to an agentic session, and a
//! custom ACP agent registration carries its program, argv and client
//! identity verbatim.

#![cfg(feature = "cli")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use agents_hub::{validate_mcp_server, AcpAgentSpec, ClientInfo, McpServer, McpTransport};

/// The three generic descriptor kinds a client may attach to `newSession`.
fn generic_descriptors() -> Vec<McpServer> {
    vec![
        McpServer::new(
            "probe-stdio",
            McpTransport::Stdio {
                command: "mcp-child".to_string(),
                args: vec!["--stdio".to_string(), "serve".to_string()],
                env_keys: vec!["PROBE_MARKER".to_string()],
            },
        ),
        McpServer::new(
            "probe-http",
            McpTransport::Http {
                url: "https://mcp.example/mcp".to_string(),
                header_env_keys: Vec::new(),
            },
        ),
        McpServer::new(
            "probe-sse",
            McpTransport::Sse {
                url: "https://mcp.example/sse".to_string(),
                header_env_keys: Vec::new(),
            },
        ),
    ]
}

#[test]
fn generic_mcp_server_descriptors_validate_verbatim() {
    let descriptors = generic_descriptors();
    assert_eq!(descriptors.len(), 3, "all three descriptors are present");

    for server in &descriptors {
        validate_mcp_server(server).expect("generic descriptor is valid");
    }

    assert_eq!(descriptors[0].name, "probe-stdio");
    match &descriptors[0].transport {
        McpTransport::Stdio {
            command,
            args,
            env_keys,
        } => {
            assert_eq!(command, "mcp-child");
            assert_eq!(args, &vec!["--stdio".to_string(), "serve".to_string()]);
            assert_eq!(env_keys, &vec!["PROBE_MARKER".to_string()]);
        }
        other => panic!("expected stdio descriptor, got {other:?}"),
    }

    assert_eq!(descriptors[1].name, "probe-http");
    match &descriptors[1].transport {
        McpTransport::Http { url, .. } => assert_eq!(url, "https://mcp.example/mcp"),
        other => panic!("expected http descriptor, got {other:?}"),
    }

    assert_eq!(descriptors[2].name, "probe-sse");
    match &descriptors[2].transport {
        McpTransport::Sse { url, .. } => assert_eq!(url, "https://mcp.example/sse"),
        other => panic!("expected sse descriptor, got {other:?}"),
    }
}

#[test]
fn invalid_mcp_server_descriptors_are_refused() {
    let bad_name = McpServer::new(
        "Bad Name",
        McpTransport::Http {
            url: "https://mcp.example/mcp".to_string(),
            header_env_keys: Vec::new(),
        },
    );
    assert!(
        validate_mcp_server(&bad_name).is_err(),
        "descriptor names must match the closed id shape"
    );

    let bad_url = McpServer::new(
        "probe-http",
        McpTransport::Http {
            url: "ftp://mcp.example/mcp".to_string(),
            header_env_keys: Vec::new(),
        },
    );
    assert!(
        validate_mcp_server(&bad_url).is_err(),
        "descriptor URLs must use http or https"
    );

    let bad_env = McpServer::new(
        "probe-stdio",
        McpTransport::Stdio {
            command: "mcp-child".to_string(),
            args: Vec::new(),
            env_keys: vec!["NOT-VALID".to_string()],
        },
    );
    assert!(
        validate_mcp_server(&bad_env).is_err(),
        "stdio env keys must be valid environment variable names"
    );
}

#[test]
fn acp_agent_spec_carries_registration_fields_verbatim() {
    let spec = AcpAgentSpec::new("probe-agent", "npx")
        .with_argv(vec!["@fixture/agent".to_string(), "--acp".to_string()])
        .with_client_info(Some(ClientInfo::new("nexus42", "0.1.0")));

    assert_eq!(spec.id, "probe-agent");
    assert_eq!(spec.program, "npx");
    assert_eq!(
        spec.argv,
        vec!["@fixture/agent".to_string(), "--acp".to_string()]
    );
    let client = spec.client_info.expect("client identity preserved");
    assert_eq!(client.name, "nexus42");
    assert_eq!(client.version, "0.1.0");
}
