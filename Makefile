.PHONY: check-local-report
check-local-report:
	cargo test --locked -j 4 -p ix-cluster --test lifecycle each_report_conforms_to_the_published_schema_and_refuses_an_unknown_member -- --test-threads=4
