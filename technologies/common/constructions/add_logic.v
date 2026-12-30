/// A narrow sum in logic. The LUT mapper reads sums of up to 3 places, or 6 with a constant.
module \$add #(
	parameter WIDTH = 1,
	parameter [WIDTH-1:0][15:0] NETS_A = 0,
	parameter [15:0] NETS_CI = 0
) (
	input [WIDTH-1:0] A, B,
	input CI,
	output [WIDTH-1:0] Y
);
	function automatic has_constant(input integer width);
		integer place;
		has_constant = 1;
		for (place = 0; place < width; place = place + 1)
			has_constant = has_constant && NETS_A[place] < 2;
	endfunction

	localparam HAS_CONSTANT = has_constant(WIDTH);
	localparam FITS = WIDTH <= (HAS_CONSTANT ? 6 : 3);
	wire _TECHMAP_FAIL_ = !FITS;
	genvar place;
	generate if (FITS) begin : fits
		wire [WIDTH:0] carry;
		assign carry[0] = CI;
		for (place = 0; place < WIDTH; place = place + 1) begin : places
			assign carry[place+1] = (A[place] & B[place]) | ((A[place] | B[place]) & carry[place]);
		end
		if (NETS_CI == 0) assign Y = A + B;
		else if (NETS_CI == 1 && HAS_CONSTANT) assign Y = (A + 1'b1) + B;
		else assign Y = A ^ B ^ carry[WIDTH-1:0];
	end endgenerate
endmodule
