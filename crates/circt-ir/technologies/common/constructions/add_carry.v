/// Only the carries of a sum, each from the places that it depends on.
module \$add #(
	parameter WIDTH = 1, NEEDS_CO = 1, NEEDS_SIGNED_CO = 1,
	parameter [WIDTH-1:0][15:0] NETS_A = 0, NETS_B = 0,
	parameter [15:0] NETS_CI = 0
) (
	input [WIDTH-1:0] A, B,
	input CI,
	output CO, SIGNED_CO
);
	localparam [WIDTH-1:0] SIGN = 1'b1 << (WIDTH - 1);
	localparam [WIDTH-1:0][15:0] NET_OF_SIGN = 1'b1 << (16 * (WIDTH - 1));
	generate
		if (NEEDS_CO) \$carry_of_places #(
			.WIDTH(WIDTH), .NETS_A(NETS_A), .NETS_B(NETS_B), .NETS_CI(NETS_CI)
		) unsigned_ (.A(A), .B(B), .CI(CI), .CO(CO));
		if (NEEDS_SIGNED_CO) \$carry_of_places #(
			.WIDTH(WIDTH), .NETS_A(NETS_A ^ NET_OF_SIGN), .NETS_B(NETS_B ^ NET_OF_SIGN),
			.NETS_CI(NETS_CI)
		) signed_ (.A(A ^ SIGN), .B(B ^ SIGN), .CI(CI), .CO(SIGNED_CO));
	endgenerate
endmodule

module \$carry_of_places #(
	parameter WIDTH = 1,
	parameter [WIDTH-1:0][15:0] NETS_A = 0, NETS_B = 0,
	parameter [15:0] NETS_CI = 0
) (
	input [WIDTH-1:0] A, B,
	input CI,
	output CO
);
	/// Where the carry into the kept places comes from.
	localparam FROM_CI = 0, FROM_A = 1;
	/// The kept places start at entry 1.
	typedef struct packed {
		integer source, source_place, count;
		logic [WIDTH:0][15:0] places;
	} kept_t;

	/// Whether two places have the same nets, or both the complements of the other ones.
	function automatic are_like(input integer one, other);
		logic [15:0] a, b;
		integer inverted;
		are_like = 0;
		for (inverted = 0; inverted < 2; inverted = inverted + 1) begin
			a = NETS_A[other] ^ inverted;
			b = NETS_B[other] ^ inverted;
			if ((NETS_A[one] == a && NETS_B[one] == b) || (NETS_A[one] == b && NETS_B[one] == a))
				are_like = 1;
		end
	endfunction

	/// Leaves out each place that passes the carry on, all below one that makes it, and a place
	/// under a like one, which decides alone.
	function automatic kept_t kept(input integer width);
		logic [15:0] a, b, carry;
		logic [WIDTH:0][15:0] places;
		integer place, count, source, source_place;
		places = 0;
		count = 0;
		source = FROM_CI;
		source_place = 0;
		carry = NETS_CI;
		for (place = 0; place < width; place = place + 1) begin
			a = NETS_A[place];
			b = NETS_B[place];
			if (a == (b ^ 1)) continue;
			if (a == b) begin
				carry = a;
				source = FROM_A;
				source_place = place;
				count = 0;
				continue;
			end
			if (count == 0) begin
				if (a == carry || b == carry) continue;
				if (b == (carry ^ 1) && a < 2) begin
					carry = a;
					source = FROM_A;
					source_place = place;
					continue;
				end
			end else if (are_like(place, places[count])) count = count - 1;
			count = count + 1;
			places[count] = place;
		end
		return '{source, source_place, count, places};
	endfunction

	localparam kept_t KEPT = kept(WIDTH);
	localparam COUNT = KEPT.count;
	wire carry;
	genvar place;
	generate
		if (KEPT.source == FROM_CI) assign carry = CI;
		else assign carry = A[KEPT.source_place];
		if (COUNT == 0) assign CO = carry;
		else begin : kept_places
			wire [COUNT-1:0] a, b;
			for (place = 0; place < COUNT; place = place + 1) begin : pairs
				assign a[place] = A[KEPT.places[place+1]];
				assign b[place] = B[KEPT.places[place+1]];
			end
			\$carry #(.WIDTH(COUNT)) top (.A(a), .B(b), .CI(carry), .CO(CO));
		end
	endgenerate
endmodule
