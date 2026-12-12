import assert from "node:assert/strict";
import test from "node:test";
import { handler } from "../src/email-message";

test("verification and recovery emails keep Cognito's placeholder and explain the right action", async () => {
  const codeParameter = "{####}";
  for (const action of ["SignUp", "ResendCode", "UpdateUserAttribute", "VerifyUserAttribute", "ForgotPassword"]) {
    const request = { codeParameter, userAttributes: { email: "private@fixture-dev.net" } };
    const result = await handler({ triggerSource: `CustomMessage_${action}`, request, response: {} });
    const { emailMessage, emailSubject } = result.response;
    assert.ok(emailMessage && emailMessage.length < 20_000);
    assert.equal(emailMessage.split(codeParameter).length, 2);
    assert.ok(!emailMessage.includes(request.userAttributes.email));
    const reset = action === "ForgotPassword";
    assert.match(emailSubject ?? "", reset ? /reset.*Crab password/i : /verify.*Crab/i);
    assert.match(emailMessage, reset ? /choose a new password/ : /confirm your email/);
  }
});

test("invitations and MFA retain Cognito's own messages", async () => {
  for (const action of ["AdminCreateUser", "Authentication"]) {
    const event = { triggerSource: `CustomMessage_${action}`, request: { codeParameter: "{####}" }, response: {} };
    assert.deepEqual((await handler(event)).response, {});
  }
});
