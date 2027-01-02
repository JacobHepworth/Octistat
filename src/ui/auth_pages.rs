use maud::{DOCTYPE, Markup, html};

use crate::models::MediaServer;
use crate::ui::layout::{OCTOPUS_FAVICON_URI, render_octopus_icon, theme_head};

pub fn render_setup_page(
    error_msg: Option<&str>,
    require_token: bool,
    token_accepted: bool,
    setup_token: Option<&str>,
) -> Markup {
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { "Initial Setup — Octistat" }
                link rel="icon" type="image/svg+xml" href=(OCTOPUS_FAVICON_URI.as_str());
                (theme_head())
            }
            body class="auth" {
                div class="panel" {
                    div class="panel-head" {
                        h1 class="line" { (render_octopus_icon(38)) "Set up Octistat" }
                    }
                    div class="panel-body" style="padding:22px; display:flex; flex-direction:column; gap:16px;" {
                        p style="color:var(--text-muted); font-size:13px;" {
                            "Use a Jellyfin or Ferrofin administrator account to connect the server, sync users and enable sign-in. For Plex, set up a local administrator below, then add the server under Settings."
                        }

                        @if let Some(err) = error_msg {
                            div role="alert" style="padding:10px 12px; border-radius:7px; background:color-mix(in srgb,var(--danger) 14%,transparent); border:1px solid color-mix(in srgb,var(--danger) 35%,transparent); color:var(--danger-ink); font-size:12.5px;" {
                                (err)
                            }
                        }

                        @if require_token && !token_accepted {
                            p style="color:var(--text-muted); font-size:13px;" {
                                "Enter the one-time setup token printed in the Octistat server logs."
                            }
                            form method="get" action="/setup" style="display:flex; flex-direction:column; gap:12px;" {
                                div class="field" {
                                    label for="auth_pages-token" { "Setup token" }
                                    input id="auth_pages-token" type="password" name="token" required autocomplete="off" autofocus;
                                }
                                button type="submit" class="btn btn-primary" style="margin-top:4px; padding:10px; font-size:13px;" {
                                    "Continue"
                                }
                            }
                        } @else {
                        // Primary Option: Sign in directly with Ferrofin / Jellyfin Admin Account
                        form method="post" action="/setup/media-server" style="display:flex; flex-direction:column; gap:12px;" {
                            @if let Some(token) = setup_token {
                                input type="hidden" name="setup_token" value=(token);
                            }
                            div class="field" {
                                label for="auth_pages-1" { "Server URL" }
                                input id="auth_pages-1" type="url" name="server_url" placeholder="http://192.168.1.10:8096" required autofocus;
                                small { "In Docker, use the server's network address. localhost would mean Octistat's own container." }
                            }
                            div class="grid-2" style="gap:10px;" {
                                div class="field" {
                                    label for="auth_pages-2" { "Server Display Name (optional)" }
                                    input id="auth_pages-2" type="text" name="server_name" autocomplete="off";
                                }
                                div class="field" {
                                    label for="auth_pages-3" { "Engine Type" }
                                    select id="auth_pages-3" name="kind" {
                                        option value="auto" { "Auto-Detect (Ferrofin / Jellyfin)" }
                                        option value="ferrofin" { "Ferrofin" }
                                        option value="jellyfin" { "Jellyfin" }
                                    }
                                }
                            }
                            div class="grid-2" style="gap:10px;" {
                                div class="field" {
                                    label for="auth_pages-4" { "Administrator username" }
                                    input id="auth_pages-4" type="text" name="username" placeholder="Administrator username" required autocomplete="username";
                                }
                                div class="field" {
                                    label for="auth_pages-5" { "Password" }
                                    input id="auth_pages-5" type="password" name="password" placeholder="••••••••••••" required autocomplete="current-password";
                                }
                            }
                            div class="field" {
                                label for="auth_pages-6" { "Server API key (optional)" }
                                input id="auth_pages-6" type="password" name="api_key" placeholder="Optional X-Emby-Token from dashboard";
                                small { "Leave blank to let Octistat reuse or create a server key. If unavailable, it will use your sign-in token." }
                            }
                            button type="submit" class="btn btn-primary" style="margin-top:4px; padding:10px; font-size:13px;" {
                                "Connect server"
                            }
                        }

                        // Fallback Option: Standalone Local Admin (for offline archive usage before adding a server)
                        details style="border-top:1px solid var(--border); padding-top:12px;" {
                            summary class="mono" style="cursor:pointer; font-size:12px; color:var(--text-dim);" {
                                "Set up a local administrator instead (Plex or offline archives)"
                            }
                            form method="post" action="/setup" style="display:flex; flex-direction:column; gap:11px; margin-top:12px;" {
                                @if let Some(token) = setup_token {
                                    input type="hidden" name="setup_token" value=(token);
                                }
                                div class="field" {
                                    label for="auth_pages-7" { "Local Admin Username" }
                                    input id="auth_pages-7" type="text" name="username" placeholder="admin" required;
                                }
                                div class="grid-2" style="gap:10px;" {
                                    div class="field" {
                                        label for="auth_pages-8" { "Password (min 12 chars)" }
                                        input id="auth_pages-8" type="password" name="password" required minlength="12";
                                    }
                                    div class="field" {
                                        label for="auth_pages-9" { "Confirm Password" }
                                        input id="auth_pages-9" type="password" name="confirm_password" required minlength="12";
                                    }
                                }
                                button type="submit" class="btn" {
                                    "Create Standalone Local Admin"
                                }
                            }
                        }
                        }
                    }
                }
            }
        }
    }
}

pub fn render_login_page(
    error_msg: Option<&str>,
    servers: &[MediaServer],
    allow_viewer_login: bool,
) -> Markup {
    // Plex servers cannot verify a username and password. Their accounts sign in at plex.tv.
    let server_sign_in = servers.iter().any(|s| !s.is_plex());
    let plex_sign_in = servers.iter().any(MediaServer::is_plex);
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { "Sign In — Octistat" }
                link rel="icon" type="image/svg+xml" href=(OCTOPUS_FAVICON_URI.as_str());
                (theme_head())
            }
            body class="auth" {
                div class="panel" {
                    div class="panel-head" {
                        h1 class="line" { (render_octopus_icon(38)) "Sign in to Octistat" }
                    }
                    div class="panel-body" style="padding:20px; display:flex; flex-direction:column; gap:14px;" {
                        @if server_sign_in || plex_sign_in {
                            p style="font-size:12.5px; color:var(--text-muted);" {
                                "Sign in with a connected media server account."
                                @if allow_viewer_login {
                                    " Administrators see the whole server. Everyone else sees only their own activity."
                                } @else {
                                    " Administrator accounts only."
                                }
                            }
                        }

                        @if let Some(err) = error_msg {
                            div role="alert" style="padding:9px 12px; border-radius:7px; background:color-mix(in srgb,var(--danger) 14%,transparent); border:1px solid color-mix(in srgb,var(--danger) 35%,transparent); color:var(--danger-ink); font-size:12px;" {
                                (err)
                            }
                        }

                        form method="post" action="/login" style="display:flex; flex-direction:column; gap:12px;" {
                            div class="field" {
                                label for="auth_pages-10" {
                                    @if server_sign_in {
                                        "Ferrofin / Jellyfin Username"
                                    } @else {
                                        "Username"
                                    }
                                }
                                input id="auth_pages-10" type="text" name="username" required autofocus autocomplete="username";
                            }
                            div class="field" {
                                label for="auth_pages-11" { "Password" }
                                input id="auth_pages-11" type="password" name="password" required[!server_sign_in] autocomplete="current-password";
                                // Jellyfin accounts can have no password.
                            }
                            button type="submit" class="btn btn-primary" style="margin-top:4px; padding:9px;" {
                                @if server_sign_in {
                                    "Sign In with Ferrofin / Jellyfin"
                                } @else {
                                    "Sign In"
                                }
                            }
                        }

                        @if plex_sign_in {
                            a href="/login/plex" class="btn" style="padding:9px; justify-content:center; text-align:center;" {
                                "Sign In with Plex"
                            }
                        }
                    }
                }
            }
        }
    }
}
