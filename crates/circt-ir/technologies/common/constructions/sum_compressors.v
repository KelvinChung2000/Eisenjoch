/// A tree of adders behind compressors, which two terms do not need.
module \$sum #(
	parameter WIDTH = 1, TERMS = 1, NEGATIVE = 0,
	parameter [TERMS-1:0][WIDTH-1:0][15:0] NETS_T = 0
) (
	input [TERMS-1:0][WIDTH-1:0] T,
	output [WIDTH-1:0] Y
);
	wire _TECHMAP_FAIL_ = TERMS < 3;
	generate if (TERMS >= 3) \$sum_tree #(
		.WIDTH(WIDTH), .TERMS(TERMS), .NEGATIVE(NEGATIVE), .NETS(NETS_T), .COMPRESS(1)
	) tree (.T(T), .Y(Y)); endgenerate
endmodule
