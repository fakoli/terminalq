# 05 — AI Design Patterns, Trust and Critique

How Bloomberg builds AI features so they are usable in a market where a wrong
number costs money — and where critics say the trust story is still thin.
Sources: S5, S6, S16–S24, S26, S32, S33.

## Part A — Design patterns Bloomberg uses

### 1. Ground in the proprietary corpus (retrieval before generation)
Every product is framed as "AI built on Bloomberg": grounded in the Terminal's
data, news, research and documents rather than a model's pre-trained memory.
[S5][S17] ASKB "coordinates a network of Bloomberg AI agents that dynamically
access Bloomberg's interconnected data, news, research and analytics" and
answers are "grounded in Bloomberg's high-quality, trusted data." [S6]

### 2. Attribute every claim, with a path back to the source
- Earnings call summary bullets **jump to the matching excerpt** in the
  transcript. [S16]
- Summary points carry **context links** into related Terminal functions
  (`MODL`, `BDVD`, `SPLC`). [S16]
- News summaries show **three bullets** and the expanded company-news summary
  carries **transparent attribution and links to underlying sources**. [S32][S18]
- ASKB answers cite original sources — including **the source chat** for a
  private IB question. [S6][S20]
- Document Insights extracts **cited text and data** so analysts can verify
  assumptions. [S5]

### 3. Put domain experts in the loop, both to train and to grade
Bloomberg Intelligence analysts (~400) helped train the earnings-summary
models and know what investors care about; news summaries are "evaluated by
the company's subject matter experts to continuously refine the LLM's
performance"; Document Insights used BI analysts plus "AI guardrail systems."
[S16][S32][S17]

### 4. Validate output before showing it
ASKB runs **validators** before an answer is shown; post-processing checks
that numbers in a summary actually came from an attributed source, "down to a
particular bullet point" (Wayne Barlow, Global Head of Terminal Products).
[S24] Automated wire stories run a certification harness against market
configurations; stories failing acceptability are not released. [S24] The
guardrail claim is also on the AI product page. [S5]

### 5. Show the computation / make it reproducible
ASKB can display the **BQL** (Bloomberg Query Language) used for analyses so
it can be inspected and reused in Excel/BQuant; ASKB Workflows and their BQL
formulas can be shared with teammates. [S22] This is a transparency pattern
borrowed from quant tooling, not an LLM feature.

### 6. Embed AI in the existing function — do not make a new destination
Earnings summaries live in the earnings/transcript workflow; news summary sits
at the top of the article; company news summary is `CN <GO>`; portfolio
commentary is inside `PORT Enterprise`; document Q&A is `DS`; ASKB is a
layer available from anywhere. Users do not change tools to get AI. [S16][S18][S19][S22]

### 7. Merge the user's private context with the market
- 2026 ASKB GA: own IB chats (3 months, cited), Worksheets/watchlists, and
  Bloomberg Drive files. [S20]
- ASKB Drive: firm research with **permissions and controls**. [S6]
- ASKB roadmap: RMS Enterprise research, `ALTD` alternative data (Second
  Measure card transactions), expert networks (Third Bridge, GLG). [S22][S34]
- Briefing/roadmap framing: connect "the inside world of a firm's own
  proprietary information and the outside world of public market data." [S22]

### 8. Turn workflows into reusable, schedulable objects
ASKB Workflows: pre-built templates or user-created agentic workflows, saved
to a library, scheduled or trigger-based (e.g. "Customised Morning Briefs"),
sharable within a firm. [S6][S22]

### 9. Permissions, entitlements and governance from day one
- ASKB Drive respects firm permissions; Personalized Lists respect consent,
  permissions and list-level limits; ASKB draws on three months of chat
  history "once enabled." [S20][S6]
- Enterprise MCP validates the firm's entitlements on every agent request,
  resolves against the Operational Datastore, caps securities/fields per call,
  and exposes metadata (definition, calculation, qualifiers) so an agent
  interprets a number correctly. [S23]
- Clients keep control of prompts/agents/models; Bloomberg hosts the data
  server. [S23]

### 10. Narrow, well-described tools for agents
Enterprise MCP deliberately ships **one security-discovery tool and one
field-discovery tool** rather than one tool per asset class; semantic search
finds fields by describing need instead of guessing mnemonics; entity
resolution maps names/tickers to instruments. Reusable **Workflow Skills**
encode procedures (point-in-time universes, corporate-action adjustment,
revision history). [S23]

### 11. A low autonomy ceiling
ASKB gathers, synthesises and returns answers to the person who asked;
Bursera's review notes that ASKB "publishes nothing" and the 2026 "agentic"
label does not mean autonomous execution. Enterprise MCP is read access; the
client's own agents decide actions under its own policy. The AI features do
not trade or move money. [S24][S23][S22]

### 12. Continuity across surfaces
ASKB thread continues desktop → mobile; pinned to the mobile tab bar;
desktop ↔ mobile parity. [S6][S20]

## Part B — Critique and open questions

These are recorded because a redesign should learn from the weaknesses, not
only the marketing.

### 1. Accuracy is not publicly benchmarked
- Bursera's review states that no public source establishes an accuracy bar
  for the deployed systems; the analyst piece it cites says "Bloomberg does
  not currently publish accuracy benchmarks for ASKB itself," while
  Bloomberg does publish historical accuracy for alternative datasets like
  Second Measure. [S24]
- BVAL publishes a "BVAL score," but Bloomberg's head of enterprise data
  pricing is explicit that the score "does not assess the accuracy of a
  price." [S24]
- The vendor's transparency features (citations, BQL, validators) are real,
  but they are process guarantees, not measured accuracy. [S24]

### 2. The news summarisation correction episode (2025)
The New York Times reported in March 2025 that Bloomberg had corrected **at
least three dozen AI-generated summaries** of articles in 2025, including a
summary of a tariff story that got the timing wrong; Talking Biz News
reported that Bloomberg's own account had **no pause and no rollback**.
[S26][S24] Bloomberg's response was to keep improving the model with expert
evaluation. [S32]

### 3. "Fluency is not truth"
A paper with Bloomberg's name on it tested eleven summarisation systems
against a trivial baseline — the first three sentences of the article that
mention the entity — and **none beat the baseline**. Related newsroom-tool
research argues for architectures that *enforce attribution* rather than
optimise for fluency, so claims can be checked. [S24]

### 4. Data mismatch is the hard part
The emissions model is the clearest example: disclosing companies report
almost everything (97% report energy use) while only 20% of non-disclosers
do; 525 of 1,000+ features are missing >90% of the time; a model trained on
disclosers leans on fields non-disclosers don't have. [S24] The lesson is
about data coverage and missingness more than model choice.

### 5. "Agentic" is ahead of autonomy
Autonomy did not rise monotonically: the two systems that publish without
per-item human approval date from 2016; the 2026 agentic product publishes
nothing. The word "agentic" entered Bloomberg's vocabulary in 2026 with
ASKB. Bloomberg's own framing: agents do "gathering data, synthesising data,
and bringing that data back to the user to make decisions" (Wayne Barlow).
[S24][S22]

### 6. Rules still do the work
Automated stories remained "rules-based structures" in Bloomberg's 2024
retrospective; IBVAL combines ML with rules-based models; BVAL's score is
not accuracy. AI is a component, not the system. [S24]

### 7. Transparency isn't verification
Showing BQL and citations tells a user *how* an answer was produced, but the
answer still depends on variable definitions, data vintage, coverage and
missingness — the analyst piece warns a discrepancy can come from reporting
period, currency or metric definitions rather than economics. [S23][S22]

### 8. Paywalls and tiers
AI capabilities are attached to subscription tiers: PORT Enterprise for
portfolio commentary; Data License for Enterprise MCP; ASKB for Terminal
subscribers (premium session at Bloomberg's AI in Finance Summit). [S19][S23]
AI is a reason to keep the seat, not a free layer.

### 9. Hype language vs evidence
Bloomberg's marketing says "reimagine the Terminal for the age of AI," "AI
built on 45 years of knowing what to know." The record shows measured stepwise
expansion (summary → Q&A → conversational agent) with expert review, not a
rewrite. [S5][S17][S24]

## Takeaways for TerminalQ

1. **Trust UI is the product.** Provenance + click-through + "show the query"
   is what makes a number usable in a decision.
2. **Validate, don't assert.** If we generate summaries, check that numbers
   trace to a fetched source; expose the fetch/query.
3. **Don't ship a benchmark-free "smart" feature.** If we claim accuracy,
   keep a test harness; if we can't measure it, label confidence honestly.
4. **Keep autonomy low by default.** Read/synthesise; user commits actions.
5. **Embed in workflow, not a new tab.** Answers belong to the question the
   user asked about a symbol/portfolio, with sources attached.
6. **Private context is the differentiator** — our local store already is
   private context; the design must make it queryable and visible.
7. **Narrow tools + good metadata beat a tool explosion** — the MCP lesson
   applies directly to our tool surface.
