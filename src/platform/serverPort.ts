/**
 * The embedded web server of a running web application, from its startup line:
 * Spring Boot ("Tomcat started on port 8080 (http) with context path '/'",
 * "Netty started on port 8080", "Undertow started on port(s) 8080 (http)",
 * "Jetty started on port(s) 8080 (http/1.1)"; Tomcat and Jetty report the servlet
 * context path on the same line, Netty and Undertow never do) and dev servers
 * (Vite "➜  Local:   http://localhost:5173/", Vue CLI "- Local:   http://localhost:8080/").
 */
const STARTED = /\b(?:Tomcat|Netty|Undertow|Jetty)\b.*?\bstarted on port(?:\(s\))?:?\s*(\d{1,5})/i;
const CONTEXT = /\bwith context path\s+['"]([^'"]*)['"]/i;
const DEV_SERVER = /https?:\/\/(?:localhost|127\.0\.0\.1|\[::1\]):(\d{2,5})\//;

export interface StartedServer {
  port: number;
  /** The servlet context path, "" for the root one. */
  path: string;
}

export function startedServer(line: string): StartedServer | null {
  if (line.includes("tarted on port")) {
    const m = STARTED.exec(line);
    if (m) {
      const port = Number(m[1]);
      if (port > 0 && port < 65536) return { port, path: contextPath(line) };
    }
  }
  // A dev server's Local URL; the "Local" check skips Vite's Network line.
  if (!line.includes("Local")) return null;
  const m = DEV_SERVER.exec(line);
  return m ? { port: Number(m[1]), path: "" } : null;
}

/** `with context path '/api'` → `/api`; `'/'` and `''` are the root one. */
function contextPath(line: string): string {
  const path = CONTEXT.exec(line)?.[1]?.trim() ?? "";
  if (!path || path === "/") return "";
  return `${path.startsWith("/") ? "" : "/"}${path.replace(/\/+$/, "")}`;
}
