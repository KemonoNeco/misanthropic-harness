# An image for the commands of security tests, with the usual network tools and a browser. Nobody but the user builds it, and the harness
# never fetches one:
#   docker build -t misan-security plugins/security/image
# Ping and whois are not here since they can't work without a network of the container's own. TargetDns asks for DNS records.
FROM python:3.12-slim-bookworm
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates chromium curl git jq netcat-openbsd nmap openssl proxychains4 ripgrep telnet wget \
    && rm -rf /var/lib/apt/lists/* \
    && pip install --no-cache-dir playwright requests
# Without such a network, programs that know no proxy are led to the only way out: proxychains4 -q nmap -sT -Pn -n --unprivileged -p 1-1000 example.com
RUN printf 'strict_chain\nquiet_mode\nproxy_dns\ntcp_read_time_out 10000\ntcp_connect_time_out 8000\n[ProxyList]\nhttp 127.0.0.1 3128\n' > /etc/proxychains4.conf
