// Surface allowlist for an authenticated workspace member. This only narrows
// what handlers may expose; handlers still enforce membership, history and role.

fn safe_id(prefix: &str, segment: &str) -> bool {
    let Some(rule) = segment.strip_prefix(prefix) else {
        return false;
    };
    let mut bytes = rule.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    matches!(first, b'a'..=b'z' | b'0'..=b'9')
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
}

pub(crate) fn member_route_allowed(method: &str, path: &str) -> bool {
    let Some(route) = path.strip_prefix("/api/v1/") else {
        return false;
    };
    let segments: Vec<_> = route.split('/').take(6).collect();
    match (method, segments.as_slice()) {
        ("GET", ["session" | "rooms" | "invitations"])
        | ("GET", ["session", "security"])
        | ("GET", ["market", "ticker" | "compare"])
        | ("GET", ["macro", "yield-curve"])
        | ("POST", ["session", "passkeys", "register" | "confirm" | "remove"])
        | ("POST", ["session", "email", "start" | "confirm" | "remove"])
        | ("POST", ["session", "elevation", "start" | "confirm"])
        | ("POST", ["session", "logout" | "password"]) => true,
        ("GET", ["invitations", id]) | ("POST", ["invitations", id, "accept"]) => {
            safe_id("inv_", id)
        }
        (
            "GET",
            ["rooms", id]
            | [
                "rooms",
                id,
                "members" | "messages" | "documents" | "catalysts" | "catalyst-heartbeat"
                | "theses" | "briefs",
            ],
        ) => safe_id("room_", id),
        ("GET", ["rooms", id, "documents", doc_id, "excerpts"]) => {
            safe_id("room_", id) && safe_id("doc_", doc_id)
        }
        ("GET", ["rooms", id, "briefs", brief_id, "markdown"]) => {
            safe_id("room_", id) && safe_id("brief_", brief_id)
        }
        (
            "POST",
            [
                "rooms",
                id,
                "messages" | "chart-snapshots" | "documents" | "theses" | "briefs",
            ]
            | ["rooms", id, "messages", "preview"]
            | ["rooms", id, "workflows", "run"],
        ) => safe_id("room_", id),
        ("PATCH", ["rooms", id, "theses", thesis_id]) => {
            safe_id("room_", id) && safe_id("ths_", thesis_id)
        }
        ("DELETE", ["rooms", id, "documents", doc_id]) => {
            safe_id("room_", id) && safe_id("doc_", doc_id)
        }
        ("DELETE", ["rooms", id, "theses", thesis_id]) => {
            safe_id("room_", id) && safe_id("ths_", thesis_id)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(path: &str) -> bool {
        member_route_allowed("GET", path)
    }
    fn post(path: &str) -> bool {
        member_route_allowed("POST", path)
    }

    #[test]
    fn allows_member_get_patterns() {
        for path in [
            "/api/v1/session",
            "/api/v1/session/security",
            "/api/v1/market/ticker",
            "/api/v1/market/compare",
            "/api/v1/macro/yield-curve",
            "/api/v1/invitations",
            "/api/v1/invitations/inv_a1",
            "/api/v1/rooms",
            "/api/v1/rooms/room_a1",
            "/api/v1/rooms/room_a1/members",
            "/api/v1/rooms/room_a1/messages",
            "/api/v1/rooms/room_a1/documents",
            "/api/v1/rooms/room_a1/documents/doc_a1/excerpts",
            "/api/v1/rooms/room_a1/catalysts",
            "/api/v1/rooms/room_a1/catalyst-heartbeat",
            "/api/v1/rooms/room_a1/theses",
            "/api/v1/rooms/room_a1/briefs",
            "/api/v1/rooms/room_a1/briefs/brief_cmp_0001/markdown",
        ] {
            assert!(get(path), "GET {path}");
        }
    }

    #[test]
    fn allows_member_post_patterns() {
        for path in [
            "/api/v1/session/logout",
            "/api/v1/session/password",
            "/api/v1/session/passkeys/register",
            "/api/v1/session/passkeys/confirm",
            "/api/v1/session/passkeys/remove",
            "/api/v1/session/email/start",
            "/api/v1/session/email/confirm",
            "/api/v1/session/email/remove",
            "/api/v1/session/elevation/start",
            "/api/v1/session/elevation/confirm",
            "/api/v1/invitations/inv_a1/accept",
            "/api/v1/rooms/room_a1/messages",
            "/api/v1/rooms/room_a1/messages/preview",
            "/api/v1/rooms/room_a1/chart-snapshots",
            "/api/v1/rooms/room_a1/documents",
            "/api/v1/rooms/room_a1/workflows/run",
            "/api/v1/rooms/room_a1/theses",
            "/api/v1/rooms/room_a1/briefs",
        ] {
            assert!(post(path), "POST {path}");
        }
        assert!(member_route_allowed(
            "DELETE",
            "/api/v1/rooms/room_a1/documents/doc_a1"
        ));
        assert!(member_route_allowed(
            "PATCH",
            "/api/v1/rooms/room_a1/theses/ths_a1"
        ));
        assert!(member_route_allowed(
            "DELETE",
            "/api/v1/rooms/room_a1/theses/ths_a1"
        ));
        assert!(!member_route_allowed(
            "PATCH",
            "/api/v1/rooms/room_a1/theses/bad_id"
        ));
        assert!(!member_route_allowed(
            "DELETE",
            "/api/v1/rooms/room_a1/theses/bad_id"
        ));
        assert!(!member_route_allowed(
            "PUT",
            "/api/v1/rooms/room_a1/theses/ths_a1"
        ));
        assert!(!member_route_allowed(
            "DELETE",
            "/api/v1/rooms/room_a1/theses"
        ));
        assert!(!get("/api/v1/rooms/room_a1/theses/ths_a1"));
        assert!(!post("/api/v1/rooms/room_a1/theses/ths_a1"));
        assert!(!get("/api/v1/rooms/room_a1/briefs/bad_id/markdown"));
        assert!(!get(
            "/api/v1/rooms/room_a1/briefs/brief_cmp_0001/markdown/extra"
        ));
        assert!(!post(
            "/api/v1/rooms/room_a1/briefs/brief_cmp_0001/markdown"
        ));
        assert!(!member_route_allowed(
            "DELETE",
            "/api/v1/rooms/room_a1/briefs/brief_cmp_0001"
        ));
        assert!(!member_route_allowed(
            "PUT",
            "/api/v1/rooms/room_a1/catalyst-heartbeat"
        ));
        assert!(!member_route_allowed(
            "POST",
            "/api/v1/rooms/room_a1/catalyst-heartbeat"
        ));
        assert!(!member_route_allowed(
            "PATCH",
            "/api/v1/rooms/room_a1/catalyst-heartbeat"
        ));
        assert!(!member_route_allowed(
            "DELETE",
            "/api/v1/rooms/room_a1/catalyst-heartbeat"
        ));
    }

    #[test]
    fn allows_safe_identifier_grammar() {
        assert!(get("/api/v1/rooms/room_0"));
        assert!(get("/api/v1/rooms/room_a.b-c_9"));
        assert!(post("/api/v1/rooms/room_z9_.-/messages"));
        assert!(get("/api/v1/invitations/inv_z9_.-"));
        assert!(post("/api/v1/invitations/inv_0/accept"));
    }

    #[test]
    fn rejects_unsafe_identifiers_and_aliases() {
        for path in [
            "/api/v1/rooms/room_",
            "/api/v1/rooms/room_A1",
            "/api/v1/rooms/room_.a",
            "/api/v1/rooms/room_a/b",
            "/api/v1/rooms/room_a%2Fb",
            "/api/v1/rooms/room_a%2Fmembers",
            "/api/v1/rooms/room_a%2Fmessages/preview",
            "/api/v1/rooms/room_a/members/extra",
            "/api/v1/rooms/room_a/membership",
            "/api/v1/rooms/room_a/messages/preview/extra",
            "/api/v1/rooms/room_a1/documents/doc_a1/excerpts/extra",
            "/api/v1/rooms/room_a1/documents/bad_id/excerpts",
            "/api/v1/rooms/room_a/",
            "/api/v1/invitations/inv_",
            "/api/v1/invitations/inv_Upper",
            "/api/v1/invitations/inv_a/accept/extra",
            "/api/v1/invitations/inv_a/acceptance",
        ] {
            assert!(!get(path), "GET {path}");
            assert!(!post(path), "POST {path}");
        }
    }

    #[test]
    fn rejects_wrong_methods_for_allowed_paths() {
        for path in [
            "/api/v1/session",
            "/api/v1/invitations",
            "/api/v1/invitations/inv_a",
            "/api/v1/rooms",
            "/api/v1/rooms/room_a",
            "/api/v1/rooms/room_a/members",
            "/api/v1/rooms/room_a/catalysts",
        ] {
            assert!(get(path), "GET {path}");
            assert!(!post(path), "POST {path}");
        }
        for path in [
            "/api/v1/session/logout",
            "/api/v1/session/password",
            "/api/v1/invitations/inv_a/accept",
            "/api/v1/rooms/room_a/messages/preview",
            "/api/v1/rooms/room_a/workflows/run",
        ] {
            assert!(post(path), "POST {path}");
            assert!(!get(path), "GET {path}");
        }
    }

    #[test]
    fn rejects_other_methods_paths_and_malformed_input() {
        for method in [
            "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "", "get", "post",
        ] {
            assert!(!member_route_allowed(method, "/api/v1/session"));
            assert!(!member_route_allowed(
                method,
                "/api/v1/rooms/room_a/messages"
            ));
        }
        for path in [
            "",
            "/",
            "//api/v1/session",
            "/api/v1/session/",
            "/api/v1/session?x=1",
            "/api/v1//rooms",
            "/api/v1/rooms/",
            "/api/v1/rooms?x=1",
            "/api/v1/admin",
            "/api/v1/admin/accounts",
            "/api/v1/access-requests",
            "/api/v1/accounts/requests",
            "/api/v1/accounts/requests/approve",
            "/api/v1/accounts/requests/decline",
            "/api/v1/accounts/mail",
            "/api/v1/accounts/invite",
            "/api/v1/accounts/resend",
            "/api/v1/invitations/email",
            "/api/v1/session/recovery/request",
            "/api/v1/session/recovery/complete",
            "/api/v1/session/passkey/start",
            "/api/v1/session/passkey/finish",
            "/api/v1/snapshots",
            "/api/v1/rooms/room_a/snapshots",
            "/api/v1/privacy",
            "/api/v1/me/privacy",
            "/api/v1/tools",
            "/api/v1/finance",
            "/api/v1/billing",
            "/api/v1/portfolio/positions",
        ] {
            assert!(!get(path), "GET {path}");
            assert!(!post(path), "POST {path}");
        }
    }

    #[test]
    fn allows_compare_and_yield_curve_get_while_denying_portfolio_positions() {
        assert!(get("/api/v1/market/compare"));
        assert!(!post("/api/v1/market/compare"));
        assert!(!member_route_allowed("PUT", "/api/v1/market/compare"));

        assert!(get("/api/v1/macro/yield-curve"));
        assert!(!post("/api/v1/macro/yield-curve"));
        assert!(!member_route_allowed("PUT", "/api/v1/macro/yield-curve"));

        assert!(!get("/api/v1/portfolio/positions"));
        assert!(!member_route_allowed("PUT", "/api/v1/portfolio/positions"));
        assert!(!post("/api/v1/portfolio/positions"));
        assert!(!member_route_allowed(
            "DELETE",
            "/api/v1/portfolio/positions"
        ));
    }
}
