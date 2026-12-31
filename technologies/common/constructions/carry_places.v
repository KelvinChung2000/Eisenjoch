/// A carry chain over all places, whose sum nobody reads.
module \$carry #(
	parameter WIDTH = 1, CHAIN_adder = 1,
	parameter [15:0] NETS_CI = 0
) (
	input [WIDTH-1:0] A, B,
	input CI,
	output CO
);
	localparam FITS = WIDTH + (NETS_CI > 1) > 8 && CHAIN_adder > 0;
	wire _TECHMAP_FAIL_ = !FITS;
	generate if (FITS) \$carry_chain #(.WIDTH(WIDTH), .CELLS(CHAIN_adder), .SHOWS_SUMS(0)) chain (
		.A(A), .B(B), .CI(CI), .Y(), .CO(CO)
	); endgenerate
endmodule
