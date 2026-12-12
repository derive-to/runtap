const form = document.querySelector("form");
const status = document.querySelector("#consent-status");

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
    if (response.status === 409) {
      const problem = await response.json();
      status.textContent = problem.error === "scope_changed"
        ? "Tool or event access changed. Reload this page to review it."
        : "Personal account access changed. Reload this page to review it.";
      return;
    }
    if (!response.ok) throw new Error("Consent was refused");
    const { location } = await response.json();
    window.location.assign(location);
  } catch {
    status.textContent = "Could not finish authorization. Start the request again from your MCP client.";
    buttons.forEach((button) => { button.disabled = false; });
  }
});
