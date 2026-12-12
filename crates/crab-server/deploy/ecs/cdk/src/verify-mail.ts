interface EmailIdentity {
  VerifiedForSendingStatus?: boolean;
  VerificationStatus?: string;
  DkimAttributes?: { SigningEnabled?: boolean; Status?: string };
}

export async function waitForMail(domain: string, describe: () => EmailIdentity) {
  // DNS can outlive a deployment. Leave the mail stack in place so a retry can resume.
  const deadline = Date.now() + 20 * 60_000;
  for (;;) {
    const { VerifiedForSendingStatus: verified, VerificationStatus: status, DkimAttributes: dkim } = describe();
    if (status === "FAILED" || dkim?.Status === "FAILED" || (dkim?.Status === "SUCCESS" && !dkim.SigningEnabled)) {
      throw new Error(`SES verification failed or signing is disabled for ${domain}. Check Easy DKIM and its three CNAME records.`);
    }
    if (verified && status === "SUCCESS" && dkim?.SigningEnabled && dkim.Status === "SUCCESS") return;
    if (Date.now() >= deadline) {
      throw new Error(`SES verification is still pending for ${domain}. Check the DKIM records and rerun deploy after DNS propagates. The mail stack remains in place.`);
    }
    await new Promise(resolve => setTimeout(resolve, 15_000));
  }
}
