Add `validates` on Order so email must be present. Register POST /orders
and implement create. Missing or empty email must write nothing and render
the form again (200 or 422) with an email input and a visible error naming
the field. A valid submission saves one order and redirects or returns 201.
