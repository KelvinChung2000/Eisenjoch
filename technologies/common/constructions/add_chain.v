/// A carry chain with only the places that need one.
module \$add #(
	parameter WIDTH = 1, NEEDS_Y = 1, NEEDS_CO = 1, CHAIN_adder = 1,
	parameter [WIDTH-1:0][15:0] NETS_A = 0, NETS_B = 0,
	parameter [15:0] NETS_CI = 0
) (
	input [WIDTH-1:0] A, B,
	input CI,
	output [WIDTH-1:0] Y,
	output CO, SIGNED_CO
);
	typedef struct packed {
		logic is_known;
		logic [15:0] sum, carry;
	} place_t;

	/// The sum and the carry of three nets, if both are one of them.
	function automatic place_t added(input [15:0] one, other, carry);
		if (one == other) return '{1, carry, one};
		if (one == (other ^ 1)) return '{1, carry ^ 1, carry};
		if (one == carry) return '{1, other, one};
		if (one == (carry ^ 1)) return '{1, other ^ 1, other};
		if (other == carry) return '{1, one, other};
		if (other == (carry ^ 1)) return '{1, one ^ 1, one};
		return 0;
	endfunction

	/// How many low places need no chain, with the net of the carry above them.
	function automatic [47:0] below(input integer width);
		integer low;
		logic [15:0] carry;
		place_t place;
		carry = NETS_CI;
		for (low = 0; low < width; low = low + 1) begin
			place = added(NETS_A[low], NETS_B[low], carry);
			if (!place.is_known || (place.carry > 1 && place.sum == (place.carry ^ 1))) break;
			carry = place.carry;
		end
		return {low, carry};
	endfunction

	/// How many of the places from `low` on have the nets of the highest one.
	function automatic integer repeated(input integer low);
		integer place;
		for (place = WIDTH - 1; place >= low; place = place - 1)
			if ({NETS_A[place], NETS_B[place]} != {NETS_A[WIDTH-1], NETS_B[WIDTH-1]}) break;
		return WIDTH - 1 - place;
	endfunction

	localparam [47:0] BELOW = below(WIDTH);
	localparam integer LOW = BELOW[47:16];
	localparam COPIES = repeated(LOW);
	localparam EQUAL = COPIES > 0 && NETS_A[WIDTH-1] == NETS_B[WIDTH-1];
	localparam OPPOSITE = COPIES > 0 && NETS_A[WIDTH-1] == (NETS_B[WIDTH-1] ^ 1);
	localparam END = WIDTH - (EQUAL || OPPOSITE ? COPIES : COPIES > 2 ? COPIES - 2 : 0);

	localparam FITS = NEEDS_Y && CHAIN_adder > 0;
	wire _TECHMAP_FAIL_ = !FITS;
	wire [LOW:0] carry;
	wire shown;
	assign carry[0] = CI;
	genvar place;
	generate
		for (place = 0; place < LOW; place = place + 1) begin : places
			assign Y[place] = A[place] ^ B[place] ^ carry[place];
			assign carry[place+1] = A[place] ^ B[place] ? carry[place] : A[place];
		end
		if (END == LOW) assign shown = carry[LOW];
		else if (FITS) begin : chain
			\$carry_chain #(
				.WIDTH(END - LOW), .CELLS(CHAIN_adder), .TAKES_CARRY(BELOW[15:0] != 0),
				.SHOWS_CARRY(NEEDS_CO || EQUAL || OPPOSITE)
			) chain (
				.A(A[END-1:LOW]), .B(B[END-1:LOW]), .CI(carry[LOW]),
				.Y(Y[END-1:LOW]), .CO(shown)
			);
		end
		if (EQUAL) assign Y[WIDTH-1:END] = {A[WIDTH-1:END], shown};
		else if (OPPOSITE) assign Y[WIDTH-1:END] = {(WIDTH-END){~shown}};
		else if (END < WIDTH) assign Y[WIDTH-1:END] = {(WIDTH-END){Y[END-1]}};
	endgenerate
	assign CO = EQUAL ? A[WIDTH-1] : shown;
	assign SIGNED_CO = A[WIDTH-1] ^ B[WIDTH-1] ? ~Y[WIDTH-1] : ~A[WIDTH-1];
endmodule
