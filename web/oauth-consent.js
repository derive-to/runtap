import mark from "./runtap.svg";
import { brandIcon } from "./brand";

const icon = document.querySelector("header img");
icon.onerror = () => icon.replaceWith(brandIcon("26"));
icon.src = icon.dataset.icon || mark;

const form = document.querySelector("form");
const status = document.querySelector("#consent-status");

function review(message) {
  const link = document.createElement("a");
  link.href = window.location.href;
  link.textContent = "Review again";
  status.replaceChildren(message + " ", link);
  link.focus();
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  const values = new URLSearchParams(new FormData(form, event.submitter));
  const buttons = Array.from(form.querySelectorAll("button"));
  buttons.forEach((button) => { button.disabled = true; });
  try {
    const response = await fetch(form.action, {
      method: "POST",
      headers: { Accept: "application/json" },
      body: values,
    });
    if (response.status === 401 || response.status === 403) {
      return review("Your sign-in changed or this request expired. Check your account before continuing.");
    }
    if (response.status === 409) {
      const problem = await response.json();
      return review(problem.error === "scope_changed"
        ? "Tool or event access changed."
        : "Personal account access changed.");
    }
    if (!response.ok) throw new Error("Consent was refused");
    const { location } = await response.json();
    window.location.assign(location);
  } catch {
    status.textContent = "Could not finish authorization. Start the request again from your MCP client.";
    buttons.forEach((button) => { button.disabled = false; });
  }
});
