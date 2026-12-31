interface MessageEvent {
  triggerSource: string;
  request: { codeParameter: string };
  response: { emailSubject?: string; emailMessage?: string };
}

export async function handler(event: MessageEvent) {
  const reset = event.triggerSource === "CustomMessage_ForgotPassword";
  if (!reset && ![
    "CustomMessage_SignUp", "CustomMessage_ResendCode",
    "CustomMessage_UpdateUserAttribute", "CustomMessage_VerifyUserAttribute",
  ].includes(event.triggerSource)) {
    // Invitations require a username placeholder, and MFA has its own message.
    return event;
  }

  const title = reset ? "Reset your Crab password" : "Verify your email for Crab";
  const instruction = reset
    ? "Enter this code on the password reset page, then choose a new password."
    : "Enter this code on the verification page to confirm your email address.";
  const notice = reset
    ? "If you didn’t request a reset, ignore this email. Your password hasn’t changed."
    : "If you didn’t request this code, you can ignore this email.";

  // Cognito replaces the placeholder after the trigger returns. Keep the body independent of user attributes.
  event.response.emailSubject = title;
  event.response.emailMessage = `<div style="background:#f6f8fb;padding:24px 12px;font:16px/1.5 Arial,sans-serif;color:#151a23">
  <div style="max-width:440px;margin:auto;background:#fff;padding:28px;border-top:3px solid #ed573b;border-radius:12px">
    <strong style="font-size:18px">Crab</strong>
    <h1 style="font-size:24px;line-height:1.25">${title}</h1>
    <p>${instruction}</p>
    <p style="background:#f6f8fb;padding:16px;text-align:center;font:bold 26px monospace;letter-spacing:3px">${event.request.codeParameter}</p>
    <p>Keep this code private.</p>
    <p style="color:#505d70;font-size:14px;margin-bottom:0">${notice}</p>
  </div>
</div>`;
  return event;
}
