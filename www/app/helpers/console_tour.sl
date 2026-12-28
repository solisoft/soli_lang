# The console section of the home page: one question, the `/__soli/` page that
# answers it, and what to look at there. The pictures are real pages of a demo
# app (`public/images/console/<id>.webp`, `<id>-small.webp` for phones).

def console_tour -> Array
  [
    {
      "id": "overview",
      "question": "What needs me first?",
      "page": "Overview",
      "path": "/__soli/",
      "production": true,
      "answer": "New errors, dead jobs and slow queries in one list, the most urgent first. Traffic, error rate and latency sit above it."
    },
    {
      "id": "errors",
      "question": "What broke?",
      "page": "Errors",
      "path": "/__soli/errors",
      "production": true,
      "answer": "Failed requests grouped by cause, with the stack, the values at that moment and a curl command that sends the request again. Secrets are removed before anything is stored."
    },
    {
      "id": "requests",
      "question": "Why is this page slow?",
      "page": "Request inspector",
      "path": "/__soli/requests",
      "production": false,
      "answer": "Every query of the request, with its time. This page loads twenty customers one by one, and the inspector counts it as an N+1."
    },
    {
      "id": "queries",
      "question": "Which query costs the most?",
      "page": "Queries",
      "path": "/__soli/slow_queries",
      "production": true,
      "answer": "All queries grouped by shape and ranked by the time they took over 24 hours. One search takes most of the database time here."
    },
    {
      "id": "inbox",
      "question": "What did the customer receive?",
      "page": "Inbox",
      "path": "/__soli/inbox",
      "production": false,
      "answer": "Without a mail server configured, each email stops here instead of leaving. You read it as the customer would, on desktop and on a phone."
    },
    {
      "id": "mutations",
      "question": "What would the tests miss?",
      "page": "Mutations",
      "path": "/__soli/mutations",
      "production": false,
      "answer": "Soli changes the code one place at a time and runs the tests again. Here < became <= and every test still passed."
    }
  ]
end
