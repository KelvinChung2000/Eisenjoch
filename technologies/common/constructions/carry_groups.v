/// Neighbouring places that fill a LUT pass a carry on or make one. A carry chain joins them.
module \$carry #(
	parameter WIDTH = 1, LUT_INPUTS = 4, CHAIN_adder = 1,
	parameter [WIDTH-1:0][15:0] NETS_A = 0, NETS_B = 0,
	parameter [15:0] NETS_CI = 0
) (
	input [WIDTH-1:0] A, B,
	input CI,
	output CO
);
	/// The first place of each group, and one past the last group.
	typedef struct packed {
		integer count;
		logic [WIDTH:0][15:0] starts;
	} groups_t;

	function automatic groups_t groups_of(input integer width);
		integer place, inputs, used;
		groups_of = 0;
		used = LUT_INPUTS;
		for (place = 0; place < width; place = place + 1) begin
			inputs = (NETS_A[place] > 1) + (NETS_B[place] > 1);
			used = used + inputs;
			if (used > LUT_INPUTS) begin
				groups_of.starts[groups_of.count] = place;
				groups_of.count = groups_of.count + 1;
				used = inputs;
			end
		end
		groups_of.starts[groups_of.count] = width;
	endfunction

	localparam groups_t GROUPS = groups_of(WIDTH);
	localparam COUNT = GROUPS.count;
	localparam FITS = WIDTH + (NETS_CI > 1) > 8 && COUNT < WIDTH && (COUNT <= 2 || CHAIN_adder > 0);
	wire _TECHMAP_FAIL_ = !FITS;
	wire [COUNT-1:0] passes, makes;
	genvar group;
	generate if (FITS) begin : fits
		for (group = 0; group < COUNT; group = group + 1) begin : groups
			localparam FIRST = GROUPS.starts[group];
			localparam SIZE = GROUPS.starts[group+1] - FIRST;
			wire [SIZE-1:0] a = A[FIRST+:SIZE], b = ~B[FIRST+:SIZE];
			assign passes[group] = a == b;
			assign makes[group] = a > b;
		end
		if (COUNT == 1) assign CO = makes[0] | (passes[0] & CI);
		else if (COUNT == 2) assign CO = makes[1] | (passes[1] & (makes[0] | (passes[0] & CI)));
		else \$carry_chain #(.WIDTH(COUNT), .CELLS(CHAIN_adder), .SHOWS_SUMS(0)) chain (
			.A(makes), .B(makes | passes), .CI(CI), .Y(), .CO(CO)
		);
	end endgenerate
endmodule
