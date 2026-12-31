//! Original, fictional examples. Never attach real evidence, a user identity,
//! portfolio sources, model timings or a provider to a scripted contribution.
pub(super) struct Story {
    pub key: &'static str,
    pub title: &'static str,
    pub question: &'static str,
    pub show: &'static str,
    pub lead: &'static str,
    pub observation: &'static str,
    pub skeptic: &'static str,
    pub challenge: &'static str,
    pub synthesis: &'static str,
}

pub(super) const STORIES: &[Story] = &[
    Story {
        key: "brief",
        title: "Demo · Morning brief",
        question: "What moved North Pier before the opening bell?",
        show: "Point to the 5% move in Mara’s note. Ask what it proves. Compare Ledger’s reply with the time of the announcement.",
        lead: "mara",
        observation: "**08:35** · North Pier rose from yesterday’s $40 close to $42 in early trading. That’s a 5% move. The shipping desk says a port contract may have landed.",
        skeptic: "ledger",
        challenge: "**08:42** · The port just announced its shortlist. North Pier is one of three bidders. The price moved seven minutes before that announcement. We still have no award notice.",
        synthesis: "**The price rose. The contract is still open.**\n\nMara can confirm the $2 move. Ledger found a shortlist, which leaves the cause unresolved.\n\n**Next check** · Compare the award notice with the trading timeline when the port publishes a winner.",
    },
    Story {
        key: "earnings",
        title: "Demo · Earnings quality",
        question: "Did Briar Works turn its higher earnings into cash?",
        show: "Compare Quill’s earnings note with Vigil’s reply. Ask which line of the sample filing changes the conclusion.",
        lead: "quill",
        observation: "**Sample income statement, p. 4** · Quarterly profit rose from $8 million to $10 million. That’s a 25% increase. Management credits a large order on the last day of the quarter.",
        skeptic: "vigil",
        challenge: "**Sample cash flow statement, p. 11** · Cash from operations fell from $7 million to $3 million. The customer still owes $5 million on that order. A late payment could explain part of the gap.",
        synthesis: "**Profit rose while cash from operations fell.**\n\nQuill found a strong quarter on paper. Vigil’s concern turns on one unpaid invoice. The figures do not tell us whether the customer will pay on time.\n\n**Next check** · Look for that $5 million collection in the next statement.",
    },
    Story {
        key: "risk",
        title: "Demo · Shared risk",
        question: "How much of a $100,000 portfolio depends on one ferry route?",
        show: "Ask how two separate holdings can lose money together. Read Mara’s reply, then show the dollar impact in Atlas’s summary.",
        lead: "vigil",
        observation: "**Sample holdings** · Harbor Freightways is worth $18,000 and Island Cold Storage is worth $12,000. The remaining $70,000 sits in other holdings. Each company is below the desk’s fictional 20% single-company limit.",
        skeptic: "mara",
        challenge: "**Shared risk** · Harbor’s trucks and Island’s chilled shipments use the same ferry. A route closure would affect both. Their combined weight is 30% of the sample portfolio.",
        synthesis: "**One route touches $30,000 of holdings.**\n\nIf both positions fell 10% and everything else stayed flat, the sample loss would be $1,800 plus $1,200, or $3,000. That is 3% of the portfolio.\n\n**Next check** · Which company has a second route? This stress test does not predict a closure.",
    },
];
