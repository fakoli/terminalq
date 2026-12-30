// Only send the three labeled fields. The sandbox owns the review queue.
const form = document.querySelector("form");
const problem = document.getElementById("problem");
const submit = form.querySelector("button");
const heading = document.querySelector("h1");

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (submit.disabled) return;
  problem.hidden = true;
  const fields = new FormData(form);
  const inquiry = {
    display_name: fields.get("display_name").trim(),
    email: fields.get("email").trim(),
    reason: fields.get("reason").replace(/\r\n?/g, "\n").trim(),
  };
  for (const [name, value] of Object.entries(inquiry)) {
    if (!value) {
      const field = form.elements.namedItem(name);
      field.value = "";
      field.reportValidity();
      return;
    }
  }
  submit.disabled = true;
  submit.textContent = "Sending…";
  try {
    const response = await fetch(form.action, {
      method: "POST",
      credentials: "omit",
      redirect: "error",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(inquiry),
      signal: AbortSignal.timeout(15000),
    });
    if (response.status === 400) {
      problem.textContent = "Check your name, email address and reason. Use a single email address without a display name.";
      problem.hidden = false;
      return;
    }
    if (response.status !== 200 || (await response.json()).ok !== true) throw new Error();
    form.reset();
    document.querySelector(".entry").hidden = true;
    document.querySelector("main").classList.add("complete");
    heading.querySelector("em").textContent = "received";
    document.title = "Request received · TerminalQ";
    heading.focus();
  } catch {
    problem.textContent = "We couldn’t confirm your request. Try again in a minute or use Contact below.";
    problem.hidden = false;
  } finally {
    submit.disabled = false;
    submit.textContent = "Send request";
  }
});
document.getElementById("fallback").hidden = true;
form.hidden = false;
