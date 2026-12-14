"""Build temporary ALB rules for a coordinated Crab restart."""

from pathlib import Path


def maintenance_rules(hostname):
    """Return create_rule parameters in installation order, without touching AWS."""
    if not hostname or any(c in hostname for c in "*?"):
        raise ValueError("maintenance requires a single exact hostname")
    page = Path(__file__).with_suffix(".html").read_text(encoding="ascii")
    if len(page) > 1024:
        raise ValueError("maintenance page exceeds the ALB fixed-response limit")

    def rule(priority, content_type, body, *conditions):
        return {
            "Priority": priority,
            "Conditions": [{"Field": "host-header", "Values": [hostname]}, *conditions],
            "Actions": [{
                "Type": "fixed-response",
                "FixedResponseConfig": {
                    "StatusCode": "503", "ContentType": content_type, "MessageBody": body,
                },
            }],
        }

    # Close all traffic first. Only HTML navigations may automatically retry.
    return (
        rule(2, "text/plain", "Crab maintenance in progress. Please retry in a few minutes."),
        rule(
            1, "text/html", page,
            {"Field": "http-request-method", "HttpRequestMethodConfig": {"Values": ["GET"]}},
            {"Field": "http-header", "HttpHeaderConfig": {
                "HttpHeaderName": "Accept", "Values": ["*text/html*"],
            }},
        ),
    )
