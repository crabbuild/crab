import { readFileSync } from "node:fs";
import { join } from "node:path";
import { aws_cognito as cognito } from "aws-cdk-lib";
import type { Construct } from "constructs";

export function crabLoginBranding(
  scope: Construct,
  userPoolId: string,
  clientId: string,
  githubIcon?: { resourceId: string; custom: Record<string, unknown> },
) {
  // Cognito needs the same SVGs as the handoff, independent of Vite's hashed output.
  const packages = join(__dirname, "../../../../../../packages");
  const ink = "151a23ff";
  const muted = "505d70ff";
  const link = "125ac4ff";
  const white = "ffffffff";
  const outlineButton = {
    lightMode: {
      defaults: { backgroundColor: white, borderColor: "8490a2ff", textColor: ink },
      hover: { backgroundColor: "f6f8fbff", borderColor: muted, textColor: ink },
      active: { backgroundColor: "e7edf5ff", borderColor: ink, textColor: ink },
    },
  };
  return new cognito.CfnManagedLoginBranding(scope, "CrabLoginBranding", {
    userPoolId,
    clientId,
    assets: [
      {
        category: "PAGE_BACKGROUND", colorMode: "LIGHT", extension: "SVG",
        bytes: readFileSync(join(packages, "ui/src/features/auth/branches.svg"), "base64"),
      },
      {
        category: "FORM_LOGO", colorMode: "LIGHT", extension: "SVG",
        bytes: readFileSync(join(packages, "web/crab.optimized.svg"), "base64"),
      },
      // Google is native. For brokered GitHub, retain Cognito's icon ID and button mapping together.
      ...(githubIcon ? [{
        category: "IDP_BUTTON_ICON", colorMode: "LIGHT", extension: "SVG",
        resourceId: githubIcon.resourceId,
        bytes: readFileSync(join(__dirname, "github.svg"), "base64"),
      }] : []),
    ],
    settings: {
      categories: {
        global: { colorSchemeMode: "LIGHT", spacingDensity: "REGULAR" },
        form: { displayGraphics: false, location: { horizontal: "CENTER", vertical: "CENTER" } },
        auth: {
          authMethodOrder: [[
            { type: "FEDERATED", display: "BUTTON" },
            { type: "USERNAME_PASSWORD", display: "INPUT" },
          ]],
          federation: { interfaceStyle: "BUTTON_LIST" },
        },
      },
      componentClasses: {
        buttons: { borderRadius: 8 },
        input: {
          borderRadius: 8,
          lightMode: { defaults: { backgroundColor: white, borderColor: "778498ff" }, placeholderColor: muted },
        },
        inputLabel: { lightMode: { textColor: ink } },
        inputDescription: { lightMode: { textColor: muted } },
        focusState: { lightMode: { borderColor: link } },
        link: { lightMode: { defaults: { textColor: link }, hover: { textColor: "093f93ff" } } },
        divider: { lightMode: { borderColor: "dce1e9ff" } },
        idpButtons: { icons: { enabled: true } },
      },
      components: {
        pageBackground: { image: { enabled: true }, lightMode: { color: "f6f8fbff" } },
        pageText: { lightMode: { headingColor: ink, bodyColor: ink, descriptionColor: muted } },
        form: {
          borderRadius: 16,
          lightMode: { backgroundColor: white, borderColor: "dce1e9ff" },
          logo: { enabled: true, formInclusion: "IN", location: "CENTER", position: "TOP" },
        },
        primaryButton: {
          lightMode: {
            defaults: { backgroundColor: "191f2aff", textColor: white },
            hover: { backgroundColor: "343a44ff", textColor: white },
            active: { backgroundColor: "0c1017ff", textColor: white },
          },
        },
        secondaryButton: outlineButton,
        idpButton: { standard: outlineButton, ...(githubIcon && { custom: githubIcon.custom }) },
      },
    },
  });
}
