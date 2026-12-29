/// A carry as a comparison in logic. The LUT mapper reads those of up to 8 places, or 64 with a
/// constant.
module \$carry #(
	parameter WIDTH = 1,
	parameter [WIDTH-1:0][15:0] NETS_A = 0,
	parameter [15:0] NETS_CI = 0
) (
	input [WIDTH-1:0] A, B,
	input CI,
	output CO
);
	function automatic has_constant(input integer width);
		integer place;
		has_constant = 1;
		for (place = 0; place < width; place = place + 1)
			has_constant = has_constant && NETS_A[place] < 2;
	endfunction

	localparam HAS_CONSTANT = NETS_CI < 2 && has_constant(WIDTH);
	wire _TECHMAP_FAIL_ = WIDTH + (NETS_CI > 1) > (HAS_CONSTANT ? 64 : 8);
	generate
		if (NETS_CI == 1) assign CO = A >= ~B;
		else if (NETS_CI == 0) assign CO = A > ~B;
		else assign CO = {A, CI} > {~B, 1'b0};
	endgenerate
endmodule
