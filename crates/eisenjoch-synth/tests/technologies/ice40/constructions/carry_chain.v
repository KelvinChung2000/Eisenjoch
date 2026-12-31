/// One place in each cell. A chain that is too long for the device continues in another one,
/// which takes the carry from a net.
module \$carry_chain #(
	parameter WIDTH = 1, CELLS = 1, TAKES_CARRY = 1, SHOWS_CARRY = 1, SHOWS_SUMS = 1
) (
	input [WIDTH-1:0] A, B,
	input CI,
	output [WIDTH-1:0] Y,
	output CO
);
	wire [WIDTH:0] carry, link;
	assign carry[0] = CI;
	assign link[0] = 1'b0;
	assign CO = carry[WIDTH];
	genvar place;
	generate
		for (place = 0; place < WIDTH; place = place + 1) begin : places
			localparam FIRST = place % CELLS == 0;
			\$adder #(.FIRST(FIRST)) adder (
				.A(A[place]), .B(B[place]),
				.CARRY(FIRST ? carry[place] : 1'b0), .CARRY_IN(FIRST ? 1'b0 : link[place]),
				.Y({carry[place+1], Y[place]}), .CARRY_OUT(link[place+1])
			);
		end
	endgenerate
endmodule
